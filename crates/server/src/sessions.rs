//! Login and guest sessions in Redis.

use std::collections::HashMap;

use actix_web::HttpRequest;
use actix_web::cookie::{Cookie, SameSite, time::Duration};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use redis::aio::ConnectionManager;
use redis::{AsyncCommands, RedisError};
use uuid::Uuid;

use crate::access::{Role, sign};

pub const COOKIE: &str = "session";
pub const LIFETIME_SECONDS: i64 = 7 * 24 * 60 * 60;

pub struct Session {
    /// Identifies the session in Redis. The cookie cannot be derived from it.
    pub key: String,
    /// `None` for guests.
    pub user: Option<Uuid>,
    pub name: String,
    pub avatar_url: Option<String>,
    /// What links gave to a guest: role and link epoch. Users have rows in
    /// `room_members` instead.
    pub rooms: HashMap<Uuid, (Role, i32)>,
}

impl Session {
    /// The same in all tabs and on all instances.
    pub fn color(&self) -> &'static str {
        const COLORS: [&str; 10] = [
            "#e05252", "#d9772b", "#b8860b", "#5a9e3d", "#2a9d8f", "#3d8bd4", "#5b6ee1", "#8e5bd0",
            "#c04fb0", "#d1477a",
        ];
        let sum: usize = self.key.bytes().map(usize::from).sum();
        COLORS[sum % COLORS.len()]
    }
}

pub struct Sessions {
    redis: ConnectionManager,
    prefix: String,
    secret: String,
}

/// 256 random bits as text.
pub fn random_id() -> String {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).expect("the system has random numbers");
    URL_SAFE_NO_PAD.encode(bytes)
}

impl Sessions {
    pub fn new(redis: ConnectionManager, prefix: &str, secret: &str) -> Self {
        Self {
            redis,
            prefix: prefix.to_owned(),
            secret: secret.to_owned(),
        }
    }

    fn redis_key(&self, session: &str) -> String {
        format!("{}session:{session}", self.prefix)
    }

    /// Someone who reads Redis sees only this hash and cannot use the session.
    fn hash(&self, id: &str) -> String {
        sign(&self.secret, &format!("session|{id}"))
    }

    /// The session of a request, if it has a valid one.
    pub async fn find(&self, request: &HttpRequest) -> Result<Option<Session>, RedisError> {
        let Some(cookie) = request.cookie(COOKIE) else {
            return Ok(None);
        };
        let key = self.hash(cookie.value());
        let mut fields: HashMap<String, String> =
            self.redis.clone().hgetall(self.redis_key(&key)).await?;
        let Some(name) = fields.remove("name") else {
            return Ok(None);
        };
        Ok(Some(Session {
            key,
            user: fields.get("user").and_then(|user| user.parse().ok()),
            name,
            avatar_url: fields.remove("avatar_url"),
            rooms: fields.iter().filter_map(read_room).collect(),
        }))
    }

    /// Starts a session and returns its cookie.
    pub async fn create(
        &self,
        name: &str,
        user: Option<(Uuid, Option<&str>)>,
    ) -> Result<(Cookie<'static>, String), RedisError> {
        let id = random_id();
        let key = self.hash(&id);
        let redis_key = self.redis_key(&key);
        let mut pipe = redis::pipe();
        pipe.atomic().hset(&redis_key, "name", name).ignore();
        if let Some((user, avatar_url)) = user {
            pipe.hset(&redis_key, "user", user.to_string()).ignore();
            if let Some(url) = avatar_url {
                pipe.hset(&redis_key, "avatar_url", url).ignore();
            }
        }
        pipe.expire(&redis_key, LIFETIME_SECONDS).ignore();
        pipe.query_async::<()>(&mut self.redis.clone()).await?;
        let cookie = secure_cookie(COOKIE, id, "/", LIFETIME_SECONDS);
        Ok((cookie, key))
    }

    /// Notes what a link gave to a guest.
    pub async fn add_room(
        &self,
        session: &str,
        room: Uuid,
        role: Role,
        epoch: i32,
    ) -> Result<(), RedisError> {
        let key = self.redis_key(session);
        // If the session ends right now, this must not leave a part of it that
        // never expires.
        redis::pipe()
            .atomic()
            .hset(
                &key,
                format!("room:{room}"),
                format!("{}:{epoch}", role.name()),
            )
            .ignore()
            .cmd("EXPIRE")
            .arg(&key)
            .arg(LIFETIME_SECONDS)
            .arg("NX")
            .ignore()
            .query_async(&mut self.redis.clone())
            .await
    }

    pub async fn delete(&self, session: &str) -> Result<(), RedisError> {
        self.redis.clone().del(self.redis_key(session)).await
    }

    /// Returns those of `sessions` that have ended.
    pub async fn ended(&self, sessions: Vec<String>) -> Result<Vec<String>, RedisError> {
        let mut pipe = redis::pipe();
        for session in &sessions {
            pipe.hexists(self.redis_key(session), "name");
        }
        let alive: Vec<bool> = pipe.query_async(&mut self.redis.clone()).await?;
        let ended = sessions.into_iter().zip(alive).filter(|(_, alive)| !alive);
        Ok(ended.map(|(session, _)| session).collect())
    }
}

fn read_room((field, value): (&String, &String)) -> Option<(Uuid, (Role, i32))> {
    let room = field.strip_prefix("room:")?.parse().ok()?;
    let (role, epoch) = value.split_once(':')?;
    Some((room, (Role::from_link(role)?, epoch.parse().ok()?)))
}

pub fn secure_cookie(
    name: &'static str,
    value: String,
    path: &'static str,
    seconds: i64,
) -> Cookie<'static> {
    Cookie::build(name, value)
        .path(path)
        .http_only(true)
        .secure(true)
        .same_site(SameSite::Lax)
        .max_age(Duration::seconds(seconds))
        .finish()
}
