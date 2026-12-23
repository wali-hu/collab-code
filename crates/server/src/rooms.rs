//! Creating, opening and managing rooms over HTTP.

use actix_web::http::header::ContentType;
use actix_web::{HttpRequest, HttpResponse, web};
use serde::Deserialize;
use serde_json::json;

use crate::access::{Role, check_token, link};
use crate::app::{Shared, query};
use crate::bus::Kind;
use crate::failure::{Answer, Failure};
use crate::login::see_other;
use crate::store::Room;

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Python,
    JavaScript,
    Rust,
}

#[derive(Deserialize)]
pub struct NewRoom {
    title: String,
    language: Language,
}

#[derive(Deserialize)]
pub struct Rename {
    title: String,
}

fn check_title(title: &str) -> Result<&str, Failure> {
    let title = title.trim();
    let is_good = (1..=100).contains(&title.chars().count()) && !title.contains(char::is_control);
    is_good
        .then_some(title)
        .ok_or(Failure::bad_request("bad_title"))
}

/// Checks the session and its role. People without a role cannot see whether
/// the room exists.
async fn member(app: &Shared, request: &HttpRequest) -> Result<(Room, Role), Failure> {
    let id = request.match_info().get("id").unwrap_or_default();
    let session = app.sessions.find(request).await?;
    let session = session.ok_or(Failure::NOT_FOUND)?;
    let access = app.access(&session, id).await?;
    access.ok_or(Failure::NOT_FOUND)
}

async fn owned(app: &Shared, request: &HttpRequest) -> Result<Room, Failure> {
    match member(app, request).await? {
        (room, Role::Owner) => Ok(room),
        _ => Err(Failure::OWNER_ONLY),
    }
}

fn links(app: &Shared, room: &Room, epoch: i32) -> HttpResponse {
    let link = |role| link(&app.config.link_secret, room.id, role, epoch);
    HttpResponse::Ok().json(json!({"edit": link(Role::Editor), "view": link(Role::Viewer)}))
}

pub async fn create(app: Shared, request: HttpRequest, new: web::Json<NewRoom>) -> Answer {
    let session = app.sessions.find(&request).await?;
    let user = session.and_then(|session| session.user);
    let user = user.ok_or(Failure::LOGIN_REQUIRED)?;
    let title = check_title(&new.title)?;
    let language = match new.language {
        Language::Python => "python",
        Language::JavaScript => "javascript",
        Language::Rust => "rust",
    };
    let id = app.store.create_room(user, title, language).await?;
    Ok(HttpResponse::Created().json(json!({"id": id})))
}

pub async fn show(app: Shared, request: HttpRequest) -> Answer {
    let (room, role) = member(&app, &request).await?;
    Ok(HttpResponse::Ok().json(json!({
        "id": room.id,
        "title": room.title,
        "language": room.language,
        "role": role.name(),
    })))
}

pub async fn rename(app: Shared, request: HttpRequest, body: web::Json<Rename>) -> Answer {
    let room = owned(&app, &request).await?;
    let title = check_title(&body.title)?;
    app.store.rename_room(room.id, title).await?;
    Ok(HttpResponse::Ok().json(json!({"id": room.id, "title": title})))
}

pub async fn delete(app: Shared, request: HttpRequest) -> Answer {
    let room = owned(&app, &request).await?;
    app.store.delete_room(room.id).await?;
    app.rooms.control(room.id, Kind::RoomDeleted, 0);
    app.bus.publish(room.id, Kind::RoomDeleted, 0, Vec::new());
    Ok(HttpResponse::NoContent().finish())
}

pub async fn show_links(app: Shared, request: HttpRequest) -> Answer {
    let room = owned(&app, &request).await?;
    Ok(links(&app, &room, room.link_epoch))
}

pub async fn reset_links(app: Shared, request: HttpRequest) -> Answer {
    let room = owned(&app, &request).await?;
    let epoch = app.store.reset_links(room.id).await?;
    let number = epoch.unsigned_abs().into();
    app.rooms.control(room.id, Kind::LinksReset, number);
    app.bus
        .publish(room.id, Kind::LinksReset, number, Vec::new());
    Ok(links(&app, &room, epoch))
}

/// The page of a room, or a link to it.
pub async fn open(app: Shared, request: HttpRequest) -> Answer {
    let Some(token) = query(&request).remove("k") else {
        member(&app, &request).await?;
        // The real page arrives in Phase 5.
        return Ok(HttpResponse::Ok()
            .content_type(ContentType::html())
            .body("<!doctype html><title>collab-code</title><p>The editor is not built yet."));
    };
    let id = request.match_info().get("id").unwrap_or_default();
    let id = id.parse().map_err(|_| Failure::NOT_FOUND)?;
    let room = app.store.room(id).await?.ok_or(Failure::NOT_FOUND)?;
    let role = check_token(&app.config.link_secret, id, room.link_epoch, &token)
        .ok_or(Failure::NOT_FOUND)?;

    let mut answer = see_other(&format!("/r/{id}"));
    let session = match app.sessions.find(&request).await? {
        Some(session) => {
            // Opening a view link does not take the edit role away.
            if app.role(&session, &room).await? >= Some(role) {
                return Ok(answer);
            }
            if let Some(user) = session.user {
                app.store
                    .add_member(id, user, role, room.link_epoch)
                    .await?;
                return Ok(answer);
            }
            session.key
        }
        None => {
            let name = format!("Guest {}", fastrand::u16(1000..10_000));
            let (cookie, key) = app.sessions.create(&name, None).await?;
            answer
                .add_cookie(&cookie)
                .expect("a session ID is a valid cookie value");
            key
        }
    };
    app.sessions
        .add_room(&session, id, role, room.link_epoch)
        .await?;
    Ok(answer)
}
