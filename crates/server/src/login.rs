//! Login through GitHub with OAuth 2.0 and PKCE.

use std::time::Duration;

use actix_web::http::header::{ACCEPT, LOCATION};
use actix_web::{HttpRequest, HttpResponse};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use redis::AsyncCommands;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::app::{Shared, query};
use crate::failure::{Answer, Failure};
use crate::sessions::{COOKIE, Session, random_id, secure_cookie};

/// Ties a login to the browser that started it.
const BROWSER_COOKIE: &str = "login";

#[derive(Serialize, Deserialize)]
struct Started {
    verifier: String,
    browser: String,
    next: String,
}

#[derive(Deserialize)]
struct Token {
    access_token: Option<String>,
}

/// The public GitHub profile. Nothing else is read.
#[derive(Deserialize)]
struct Profile {
    id: i64,
    login: String,
    avatar_url: Option<String>,
}

pub fn http_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        // GitHub refuses requests without one.
        .user_agent("collab-code")
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

/// Whether a redirect to `next` stays on our own site.
fn is_own_path(next: &str) -> bool {
    next.starts_with('/')
        && !next.starts_with("//")
        && !next.contains(|c: char| c == '\\' || c.is_control())
        && next.len() <= 500
}

pub async fn start(app: Shared, request: HttpRequest) -> Answer {
    let next = query(&request).remove("next").unwrap_or("/".into());
    if !is_own_path(&next) {
        return Err(Failure::bad_request("bad_next"));
    }
    // Logins in several tabs have to share the cookie.
    let browser = request
        .cookie(BROWSER_COOKIE)
        .map(|cookie| cookie.value().to_owned())
        .filter(|value| value.len() == 43)
        .unwrap_or_else(random_id);
    let state = random_id();
    let started = Started {
        verifier: random_id(),
        browser,
        next,
    };
    let oauth = &app.config.oauth;
    let value = json!(started).to_string();
    app.redis
        .clone()
        .set_ex::<_, _, ()>(state_key(&app, &state), value, oauth.state_seconds)
        .await?;

    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(started.verifier.as_bytes()));
    let mut url = oauth.authorize_url.clone();
    url.query_pairs_mut()
        .append_pair("client_id", &oauth.client_id)
        .append_pair("response_type", "code")
        .append_pair("redirect_uri", &callback_url(&app))
        .append_pair("state", &state)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");
    let seconds = oauth.state_seconds as i64;
    Ok(HttpResponse::SeeOther()
        .cookie(secure_cookie(
            BROWSER_COOKIE,
            started.browser,
            "/auth",
            seconds,
        ))
        .insert_header((LOCATION, url.as_str()))
        .finish())
}

pub async fn callback(app: Shared, request: HttpRequest) -> Answer {
    let query = query(&request);
    let invalid = || Failure::bad_request("login_expired");
    let state = query.get("state").ok_or_else(invalid)?;
    // Deleted at once, so that it works only one time.
    let started: Option<String> = app.redis.clone().get_del(state_key(&app, state)).await?;
    let started: Started = started
        .and_then(|value| serde_json::from_str(&value).ok())
        .ok_or_else(invalid)?;
    let browser = request.cookie(BROWSER_COOKIE);
    if browser.is_none_or(|cookie| cookie.value() != started.browser) {
        return Err(invalid());
    }
    if query.contains_key("error") {
        return Ok(see_other("/?login=cancelled"));
    }
    let code = query.get("code").ok_or_else(invalid)?;
    let profile = profile(&app, code, &started.verifier).await?;

    let avatar_url = profile
        .avatar_url
        .filter(|url| url.starts_with("https://") && url.len() <= 500);
    let avatar_url = avatar_url.as_deref();
    let user = app
        .store
        .log_in(profile.id, &profile.login, avatar_url)
        .await?;
    // A new session, so that nobody can prepare one for someone else.
    if let Some(old) = app.sessions.find(&request).await? {
        keep_guest_roles(&app, &old, user).await?;
        app.sessions.delete(&old.key).await?;
    }
    let (cookie, _) = app
        .sessions
        .create(&profile.login, Some((user, avatar_url)))
        .await?;
    let mut answer = see_other(&started.next);
    answer
        .add_cookie(&cookie)
        .expect("a session ID is a valid cookie value");
    Ok(answer)
}

/// Exchanges the code for a token, and uses that once to read the profile.
async fn profile(app: &Shared, code: &str, verifier: &str) -> Result<Profile, Failure> {
    let oauth = &app.config.oauth;
    let failed = |error: reqwest::Error| {
        // Without the URL, which is configured but could have anything in it.
        tracing::error!(error = %error.without_url(), "the login server");
        Failure::LOGIN_SERVER
    };
    let answer = app
        .http
        .post(oauth.token_url.clone())
        .header(ACCEPT.as_str(), "application/json")
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", &oauth.client_id),
            ("client_secret", &oauth.client_secret),
            ("redirect_uri", &callback_url(app)),
            ("code", code),
            ("code_verifier", verifier),
        ])
        .send()
        .await
        .map_err(failed)?;
    if answer.status().is_server_error() {
        return Err(Failure::LOGIN_SERVER);
    }
    // For a code that is not valid, GitHub answers 200 without a token.
    let token: Token = answer.json().await.map_err(failed)?;
    let token = token
        .access_token
        .ok_or(Failure::bad_request("login_expired"))?;
    let answer = app
        .http
        .get(oauth.user_url.clone())
        .header(ACCEPT.as_str(), "application/json")
        .bearer_auth(token)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(failed)?;
    answer.json().await.map_err(failed)
}

/// Someone who joined rooms as a guest stays in them after logging in.
async fn keep_guest_roles(app: &Shared, old: &Session, user: uuid::Uuid) -> Result<(), Failure> {
    if old.user.is_some() {
        return Ok(());
    }
    for (room, (role, epoch)) in &old.rooms {
        let Some(room) = app.store.room(*room).await? else {
            continue;
        };
        if room.link_epoch == *epoch && room.owner != user {
            app.store.add_member(room.id, user, *role, *epoch).await?;
        }
    }
    Ok(())
}

pub async fn logout(app: Shared, request: HttpRequest) -> Answer {
    let session = app.sessions.find(&request).await?;
    let session = session.ok_or(Failure::LOGIN_REQUIRED)?;
    app.sessions.delete(&session.key).await?;
    Ok(HttpResponse::NoContent()
        .cookie(secure_cookie(COOKIE, String::new(), "/", 0))
        .finish())
}

pub async fn me(app: Shared, request: HttpRequest) -> Answer {
    let session = app.sessions.find(&request).await?;
    let session = session.filter(|s| s.user.is_some());
    let session = session.ok_or(Failure::LOGIN_REQUIRED)?;
    Ok(HttpResponse::Ok().json(json!({
        "id": session.user,
        "login": session.name,
        "avatar_url": session.avatar_url,
    })))
}

fn state_key(app: &Shared, state: &str) -> String {
    format!("{}oauth:{state}", app.config.redis_prefix)
}

fn callback_url(app: &Shared) -> String {
    format!("{}/auth/callback", app.config.public_url)
}

pub fn see_other(location: &str) -> HttpResponse {
    HttpResponse::SeeOther()
        .insert_header((LOCATION, location))
        .finish()
}

#[cfg(test)]
mod tests {
    use super::is_own_path;

    #[test]
    fn redirects_stay_on_our_site() {
        for path in ["/", "/rooms", "/r/1?x=//y"] {
            assert!(is_own_path(path), "{path}");
        }
        for path in [
            "",
            "rooms",
            "//evil.example",
            "/\\evil.example",
            "https://e",
            "/\t/e",
        ] {
            assert!(!is_own_path(path), "{path}");
        }
    }
}
