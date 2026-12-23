//! Roles, and the links that give them (docs/SPEC.md, section 4.3).

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use uuid::Uuid;

/// From weakest to strongest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    Viewer,
    Editor,
    Owner,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Editor => "editor",
            Self::Owner => "owner",
        }
    }

    /// A role that a link can give.
    pub fn from_link(name: &str) -> Option<Self> {
        match name {
            "viewer" => Some(Self::Viewer),
            "editor" => Some(Self::Editor),
            _ => None,
        }
    }

    pub fn can_edit(self) -> bool {
        self >= Self::Editor
    }
}

/// HMAC-SHA256 of `message`, as text for a URL.
pub fn sign(secret: &str, message: &str) -> String {
    URL_SAFE_NO_PAD.encode(mac(secret, message).finalize().into_bytes())
}

fn mac(secret: &str, message: &str) -> Hmac<Sha256> {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(secret.as_bytes())
        .expect("HMAC takes keys of any length");
    mac.update(message.as_bytes());
    mac
}

fn sign_link(secret: &str, room: Uuid, role: Role, epoch: i32) -> Hmac<Sha256> {
    mac(secret, &format!("{room}|{}|{epoch}", role.name()))
}

/// Path of the link that gives `role` until the links are reset.
pub fn link(secret: &str, room: Uuid, role: Role, epoch: i32) -> String {
    let token = sign_link(secret, room, role, epoch).finalize().into_bytes();
    let first = if role.can_edit() { 'e' } else { 'v' };
    format!("/r/{room}?k={first}{}", URL_SAFE_NO_PAD.encode(token))
}

/// The role that a token gives, or `None` if it is not valid.
pub fn check_token(secret: &str, room: Uuid, epoch: i32, token: &str) -> Option<Role> {
    let (role, token) = match token.split_at_checked(1)? {
        ("e", rest) => (Role::Editor, rest),
        ("v", rest) => (Role::Viewer, rest),
        _ => return None,
    };
    let token = URL_SAFE_NO_PAD.decode(token).ok()?;
    let expected = sign_link(secret, room, role, epoch);
    expected.verify_slice(&token).ok()?;
    Some(role)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_valid_only_for_its_room_role_and_epoch() {
        let room = Uuid::from_u128(1);
        for role in [Role::Viewer, Role::Editor] {
            let link = link("secret", room, role, 3);
            let token = link.split_once("?k=").unwrap().1;
            assert_eq!(check_token("secret", room, 3, token), Some(role));
            assert_eq!(check_token("secret", room, 4, token), None);
            assert_eq!(check_token("other", room, 3, token), None);
            assert_eq!(check_token("secret", Uuid::from_u128(2), 3, token), None);
            let other = if role == Role::Viewer { "e" } else { "v" };
            let altered = format!("{other}{}", &token[1..]);
            assert_eq!(check_token("secret", room, 3, &altered), None);
            assert_eq!(check_token("secret", room, 3, &token[..20]), None);
        }
        for token in ["", "e", "v", "é", "o123"] {
            assert_eq!(check_token("secret", room, 3, token), None);
        }
    }
}
