use std::collections::BTreeMap;

use reqwest::header::{COOKIE, LOCATION, ORIGIN, SET_COOKIE};
use reqwest::{Client as Http, Method, StatusCode, redirect};
use serde_json::{Value, json};
use url::Url;

use super::Server;
use super::server::PUBLIC_URL;

/// A browser profile: it keeps cookies and never follows redirects by itself.
#[derive(Clone)]
pub struct User {
    http: Http,
    pub cookies: BTreeMap<String, String>,
    /// Sent with every request that changes something.
    pub origin: Option<String>,
    pub login: String,
}

pub struct Response {
    pub status: StatusCode,
    pub location: Option<String>,
    pub set_cookies: Vec<String>,
    pub body: String,
}

impl Response {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|_| panic!("{} with a body that is not JSON", self.status))
    }
}

impl User {
    /// Someone without any session.
    pub fn stranger() -> Self {
        let http = Http::builder()
            .redirect(redirect::Policy::none())
            .no_proxy()
            .build()
            .unwrap();
        Self {
            http,
            cookies: BTreeMap::new(),
            origin: Some(PUBLIC_URL.to_owned()),
            login: String::new(),
        }
    }

    /// Someone who has logged in through the OAuth server.
    pub async fn logged_in(server: &Server, login: &str) -> Self {
        let mut user = Self::stranger();
        // Every test has its own database, so a number from the name is enough.
        let id = login
            .bytes()
            .fold(1000, |n, b| n * 31 % 1_000_003 + u64::from(b));
        user.log_in(server, id, login).await;
        user
    }

    pub async fn log_in(&mut self, server: &Server, github_id: u64, login: &str) -> Response {
        let callback = self.approve_login(server, github_id, login).await;
        let response = self.get(server, &callback).await;
        assert_eq!(response.status, StatusCode::SEE_OTHER, "{}", response.body);
        self.login = login.to_owned();
        response
    }

    /// Goes through the login up to the redirect back to us, and returns the
    /// path and query of that redirect without opening it.
    pub async fn approve_login(&mut self, server: &Server, github_id: u64, login: &str) -> String {
        let start = self.get(server, "/auth/github").await;
        assert_eq!(start.status, StatusCode::SEE_OTHER, "{}", start.body);
        let authorize = start.location.expect("redirect to the OAuth server");
        let claims = json!({
            "id": github_id,
            "login": login,
            "avatar_url": format!("https://avatars.example/{github_id}"),
        });
        let approved = self
            .http
            .post(&authorize)
            .form(&[("username", login), ("claims", &claims.to_string())])
            .send()
            .await
            .unwrap();
        let back = approved.headers()[LOCATION].to_str().unwrap();
        let path = back
            .strip_prefix(PUBLIC_URL)
            .expect("the OAuth server redirects to our public URL");
        path.to_owned()
    }

    pub async fn get(&mut self, server: &Server, path: &str) -> Response {
        self.request(server, Method::GET, path, None).await
    }

    pub async fn post(&mut self, server: &Server, path: &str, body: Value) -> Response {
        self.request(server, Method::POST, path, Some(body)).await
    }

    pub async fn patch(&mut self, server: &Server, path: &str, body: Value) -> Response {
        self.request(server, Method::PATCH, path, Some(body)).await
    }

    pub async fn delete(&mut self, server: &Server, path: &str) -> Response {
        self.request(server, Method::DELETE, path, None).await
    }

    async fn request(
        &mut self,
        server: &Server,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Response {
        assert!(path.starts_with('/'), "{path} is not a path");
        let changes_something = method != Method::GET;
        let url = format!("http://{}{path}", server.address);
        let mut request = self.http.request(method, url);
        if let Some(cookies) = self.cookie_header() {
            request = request.header(COOKIE, cookies);
        }
        if let Some(origin) = self.origin.as_ref().filter(|_| changes_something) {
            request = request.header(ORIGIN, origin);
        }
        if let Some(body) = body {
            request = request
                .header("content-type", "application/json")
                .body(body.to_string());
        }
        let response = request.send().await.unwrap();
        let text = |value: &reqwest::header::HeaderValue| value.to_str().unwrap().to_owned();
        let headers = response.headers();
        let location = headers.get(LOCATION).map(text);
        let set_cookies: Vec<String> = headers.get_all(SET_COOKIE).iter().map(text).collect();
        for cookie in &set_cookies {
            self.keep_cookie(cookie);
        }
        Response {
            status: response.status(),
            location,
            set_cookies,
            body: response.text().await.unwrap(),
        }
    }

    pub fn cookie_header(&self) -> Option<String> {
        let pairs: Vec<_> = self
            .cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        (!pairs.is_empty()).then(|| pairs.join("; "))
    }

    fn keep_cookie(&mut self, header: &str) {
        let (pair, attributes) = header.split_once(';').unwrap_or((header, ""));
        let (name, value) = pair.split_once('=').expect("cookie has a value");
        let expired = attributes.to_ascii_lowercase().contains("max-age=0");
        if expired || value.is_empty() {
            self.cookies.remove(name);
        } else {
            self.cookies.insert(name.to_owned(), value.to_owned());
        }
    }

    /// Creates a room and returns its ID.
    pub async fn create_room(&mut self, server: &Server) -> String {
        let body = json!({"title": "Test room", "language": "python"});
        let response = self.post(server, "/api/rooms", body).await;
        assert_eq!(response.status, StatusCode::CREATED, "{}", response.body);
        response.json()["id"].as_str().unwrap().to_owned()
    }

    /// Returns the current edit and view links as paths.
    pub async fn links(&mut self, server: &Server, room: &str) -> (String, String) {
        let response = self.get(server, &format!("/api/rooms/{room}/links")).await;
        assert_eq!(response.status, StatusCode::OK, "{}", response.body);
        links_from(&response)
    }

    pub async fn reset_links(&mut self, server: &Server, room: &str) -> (String, String) {
        let path = format!("/api/rooms/{room}/links/reset");
        let response = self.post(server, &path, json!({})).await;
        assert_eq!(response.status, StatusCode::OK, "{}", response.body);
        links_from(&response)
    }

    /// Opens a link that must work.
    pub async fn open_link(&mut self, server: &Server, link: &str) {
        let response = self.get(server, link).await;
        assert_eq!(response.status, StatusCode::SEE_OTHER, "{}", response.body);
        let target = Url::parse(PUBLIC_URL).unwrap();
        let target = target.join(&response.location.unwrap()).unwrap();
        assert_eq!(target.query(), None, "the token stays in the address bar");
    }

    pub async fn role(&mut self, server: &Server, room: &str) -> Option<String> {
        let response = self.get(server, &format!("/api/rooms/{room}")).await;
        match response.status {
            StatusCode::OK => Some(response.json()["role"].as_str().unwrap().to_owned()),
            StatusCode::NOT_FOUND => None,
            status => panic!("unexpected {status}: {}", response.body),
        }
    }
}

fn links_from(response: &Response) -> (String, String) {
    let links = response.json();
    let link = |role: &str| links[role].as_str().unwrap().to_owned();
    (link("edit"), link("view"))
}
