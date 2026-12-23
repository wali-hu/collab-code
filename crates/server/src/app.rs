//! What all parts of one instance share.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use actix_web::{HttpRequest, web};
use redis::aio::ConnectionManager;
use tokio::runtime::Handle;
use tokio::sync::watch;
use uuid::Uuid;

use crate::access::Role;
use crate::budgets::{AuthorBudgets, WorkBudgets};
use crate::bus::Bus;
use crate::config::Config;
use crate::failure::Failure;
use crate::registry::Registry;
use crate::sessions::{Session, Sessions};
use crate::store::{Room, Store};

pub struct App {
    pub config: Config,
    pub store: Store,
    pub redis: ConnectionManager,
    pub sessions: Sessions,
    pub bus: Bus,
    pub work: WorkBudgets,
    pub authors: AuthorBudgets,
    pub rooms: Registry,
    pub http: reqwest::Client,
    /// Becomes true when the shutdown begins.
    pub draining: watch::Sender<bool>,
    /// Open WebSockets.
    pub connections: AtomicUsize,
    /// Rooms run here, and not on the threads that serve sockets.
    pub runtime: Handle,
}

pub type Shared = web::Data<App>;

impl App {
    pub fn is_draining(&self) -> bool {
        *self.draining.borrow()
    }

    /// Returns when the shutdown begins.
    pub async fn shutdown_begins(&self) {
        // Cannot fail, because the sender is right here.
        let _ = self.draining.subscribe().wait_for(|begun| *begun).await;
    }

    /// Finds the room and the role that a session has in it.
    pub async fn access(
        &self,
        session: &Session,
        room: &str,
    ) -> Result<Option<(Room, Role)>, Failure> {
        let Ok(id) = room.parse::<Uuid>() else {
            return Ok(None);
        };
        let Some(room) = self.store.room(id).await? else {
            return Ok(None);
        };
        let role = self.role(session, &room).await?;
        Ok(role.map(|role| (room, role)))
    }

    pub async fn role(&self, session: &Session, room: &Room) -> Result<Option<Role>, Failure> {
        let Some(user) = session.user else {
            let role = session.rooms.get(&room.id);
            return Ok(role
                .filter(|(_, epoch)| *epoch == room.link_epoch)
                .map(|(role, _)| *role));
        };
        if user == room.owner {
            return Ok(Some(Role::Owner));
        }
        Ok(self.store.member(room, user).await?)
    }
}

/// The query of a request. Later values win.
pub fn query(request: &HttpRequest) -> HashMap<String, String> {
    web::Query::<Vec<(String, String)>>::from_query(request.query_string())
        .map(|query| query.into_inner().into_iter().collect())
        .unwrap_or_default()
}

/// A shared reference for tasks outside of the web framework.
pub fn share(app: &Shared) -> Arc<App> {
    Arc::clone(app)
}
