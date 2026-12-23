//! Everything that is stored in Postgres.

use std::time::Duration;

use sqlx::postgres::{PgPoolOptions, PgRow};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::access::Role;

#[derive(Clone)]
pub struct Store {
    pool: PgPool,
}

pub struct Room {
    pub id: Uuid,
    pub owner: Uuid,
    pub title: String,
    pub language: String,
    pub link_epoch: i32,
}

/// The saved parts of a document.
pub struct Saved {
    pub state: Option<Vec<u8>>,
    /// Updates since the last compaction, oldest first.
    pub updates: Vec<(i64, Vec<u8>)>,
}

const FOREIGN_KEY_VIOLATION: &str = "23503";

impl Store {
    /// Connects and creates or updates the tables.
    pub async fn open(url: &str) -> Result<Self, sqlx::Error> {
        let pool = PgPoolOptions::new()
            .max_connections(10)
            .acquire_timeout(Duration::from_secs(5))
            .connect(url)
            .await?;
        sqlx::migrate!().run(&pool).await?;
        Ok(Self { pool })
    }

    pub async fn ping(&self) -> Result<(), sqlx::Error> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }

    /// Creates the user at the first login, and updates the name after that.
    pub async fn log_in(
        &self,
        github_id: i64,
        login: &str,
        avatar_url: Option<&str>,
    ) -> Result<Uuid, sqlx::Error> {
        sqlx::query_scalar(
            "INSERT INTO users (id, github_id, login, avatar_url) VALUES ($1, $2, $3, $4)
             ON CONFLICT (github_id) DO UPDATE SET login = $3, avatar_url = $4
             RETURNING id",
        )
        .bind(Uuid::new_v4())
        .bind(github_id)
        .bind(login)
        .bind(avatar_url)
        .fetch_one(&self.pool)
        .await
    }

    pub async fn create_room(
        &self,
        owner: Uuid,
        title: &str,
        language: &str,
    ) -> Result<Uuid, sqlx::Error> {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO rooms (id, owner_id, title, language) VALUES ($1, $2, $3, $4)")
            .bind(id)
            .bind(owner)
            .bind(title)
            .bind(language)
            .execute(&self.pool)
            .await?;
        Ok(id)
    }

    /// Returns `None` for deleted rooms, too.
    pub async fn room(&self, id: Uuid) -> Result<Option<Room>, sqlx::Error> {
        let row = sqlx::query(
            "SELECT owner_id, title, language, link_epoch FROM rooms
             WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row: PgRow| {
            Ok(Room {
                id,
                owner: row.try_get(0)?,
                title: row.try_get(1)?,
                language: row.try_get(2)?,
                link_epoch: row.try_get(3)?,
            })
        })
        .transpose()
    }

    /// The role that a link gave to a user, unless the links were reset since.
    pub async fn member(&self, room: &Room, user: Uuid) -> Result<Option<Role>, sqlx::Error> {
        let role: Option<String> = sqlx::query_scalar(
            "SELECT role FROM room_members
             WHERE room_id = $1 AND user_id = $2 AND link_epoch = $3",
        )
        .bind(room.id)
        .bind(user)
        .bind(room.link_epoch)
        .fetch_optional(&self.pool)
        .await?;
        Ok(role.as_deref().and_then(Role::from_link))
    }

    /// Records a role from a link. Never takes a stronger role away.
    pub async fn add_member(
        &self,
        room: Uuid,
        user: Uuid,
        role: Role,
        epoch: i32,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO room_members AS old (room_id, user_id, role, link_epoch)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (room_id, user_id) DO UPDATE
             SET role = excluded.role, link_epoch = excluded.link_epoch, joined_at = now()
             WHERE old.link_epoch < excluded.link_epoch
                OR (old.link_epoch = excluded.link_epoch AND excluded.role = 'editor')",
        )
        .bind(room)
        .bind(user)
        .bind(role.name())
        .bind(epoch)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn rename_room(&self, room: Uuid, title: &str) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE rooms SET title = $2 WHERE id = $1")
            .bind(room)
            .bind(title)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_room(&self, room: Uuid) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE rooms SET deleted_at = now() WHERE id = $1 AND deleted_at IS NULL")
            .bind(room)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Makes all links of a room invalid and returns the new epoch.
    pub async fn reset_links(&self, room: Uuid) -> Result<i32, sqlx::Error> {
        sqlx::query_scalar(
            "UPDATE rooms SET link_epoch = link_epoch + 1 WHERE id = $1 RETURNING link_epoch",
        )
        .bind(room)
        .fetch_one(&self.pool)
        .await
    }

    /// Reads a document, and notes that the room is in use.
    pub async fn load(&self, room: Uuid) -> Result<Saved, sqlx::Error> {
        sqlx::query("UPDATE rooms SET last_active_at = now() WHERE id = $1")
            .bind(room)
            .execute(&self.pool)
            .await?;
        // One snapshot, so that no compaction can happen between the two reads.
        let mut transaction = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await?;
        let saved = read(&mut transaction, room).await?;
        transaction.commit().await?;
        Ok(saved)
    }

    /// Saves updates. Returns false if the room does not exist anymore.
    pub async fn append(&self, room: Uuid, updates: &[Vec<u8>]) -> Result<bool, sqlx::Error> {
        let result = sqlx::query(
            "INSERT INTO room_updates (room_id, payload) SELECT $1, unnest($2::bytea[])",
        )
        .bind(room)
        .bind(updates)
        .execute(&self.pool)
        .await;
        match result {
            Ok(_) => Ok(true),
            Err(sqlx::Error::Database(error))
                if error.code().as_deref() == Some(FOREIGN_KEY_VIOLATION) =>
            {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    /// Replaces saved updates by one compacted state. `merge` gets everything
    /// that is saved, and returns the new state and the updates in it. Only
    /// those are deleted. Does nothing if another instance is at it.
    pub async fn compact<F>(
        &self,
        room: Uuid,
        merge: impl FnOnce(Saved) -> F,
    ) -> Result<(), sqlx::Error>
    where
        F: Future<Output = Option<(Vec<u8>, Vec<i64>)>>,
    {
        let mut transaction = self.pool.begin().await?;
        let locked: bool = sqlx::query_scalar(
            "SELECT pg_try_advisory_xact_lock(hashtextextended('compact:' || $1, 0))",
        )
        .bind(room.to_string())
        .fetch_one(&mut *transaction)
        .await?;
        if !locked {
            return Ok(());
        }
        let saved = read(&mut transaction, room).await?;
        let Some((state, merged)) = merge(saved).await else {
            return Ok(());
        };
        sqlx::query(
            "INSERT INTO room_state (room_id, state) VALUES ($1, $2)
             ON CONFLICT (room_id) DO UPDATE SET state = $2, updated_at = now()",
        )
        .bind(room)
        .bind(state)
        .execute(&mut *transaction)
        .await?;
        sqlx::query("DELETE FROM room_updates WHERE id = ANY($1)")
            .bind(merged)
            .execute(&mut *transaction)
            .await?;
        sqlx::query("UPDATE rooms SET last_active_at = now() WHERE id = $1")
            .bind(room)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await
    }
}

async fn read(connection: &mut sqlx::PgConnection, room: Uuid) -> Result<Saved, sqlx::Error> {
    let state = sqlx::query_scalar("SELECT state FROM room_state WHERE room_id = $1")
        .bind(room)
        .fetch_optional(&mut *connection)
        .await?;
    let updates =
        sqlx::query_as("SELECT id, payload FROM room_updates WHERE room_id = $1 ORDER BY id")
            .bind(room)
            .fetch_all(connection)
            .await?;
    Ok(Saved { state, updates })
}
