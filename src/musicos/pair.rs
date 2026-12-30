//! Asking a player to be let in. The user opens a page of the player's, checks
//! the code there and, with High Security on, taps Approve on the Walkman.
//!
//! The token is good for 30 days, from any address.

use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::client::{self, answer, text, Found, Kind, Result, Token, Trouble};

const ASK: &str = "/api/v1/auth/agent/request";

/// How long to leave between two looks at whether it was approved.
pub const PAUSE: Duration = Duration::from_secs(2);

/// What the app asks to be allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wish {
    /// To list and read files.
    Look,
    /// To sync: also to add, replace and trash files.
    Sync,
}

impl Wish {
    fn scopes(self) -> &'static [&'static str] {
        match self {
            Wish::Look => &["read"],
            Wish::Sync => &["read", "write", "delete"],
        }
    }
}

/// A request the user has yet to approve.
pub struct Request {
    /// The page to open.
    pub page: String,
    /// What it must show there.
    pub code: String,
    until: Instant,
    id: String,
    secret: String,
    wish: Wish,
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("page", &self.page)
            .field("wish", &self.wish)
            .finish_non_exhaustive()
    }
}

/// Asks to be let in. Then call [`Request::look`] until it was approved.
pub fn ask(player: &Found, wish: Wish) -> Result<Request> {
    let send = json!({ "name": crate::channel::APP_TITLE, "scopes": wish.scopes() });
    let asked = client::json(answer(ASK, player.request("POST", ASK).send_json(send))?)?;
    let code = text(&asked, "user_code")?;
    // it is shown, as part of an address too
    if code.is_empty() || code.len() > 16 || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(Trouble::changed("usable code"));
    }
    let wait = asked["expires_in"].as_u64().unwrap_or(300).min(3600);
    Ok(Request {
        page: player.page(&format!("/pair-agent?code={code}")),
        code,
        until: Instant::now() + Duration::from_secs(wait),
        id: text(&asked, "request_id")?,
        secret: text(&asked, "poll_secret")?,
        wish,
    })
}

impl Request {
    /// How long the user still has.
    pub fn left(&self) -> Duration {
        self.until.saturating_duration_since(Instant::now())
    }

    /// Looks once whether it was approved. `None`: not yet. An error is final.
    ///
    /// The player gives the token once only, so what comes back has to be kept.
    pub fn look(&self, player: &Found) -> Result<Option<Token>> {
        let path = format!("{ASK}/{}", self.id);
        let request = player
            .request("GET", &path)
            .set("X-Poll-Secret", &self.secret);
        let said = match answer(&path, request.call()).and_then(client::json) {
            Ok(said) => said,
            // Wi-Fi comes and goes; the request is still open
            Err(t) if t.kind == Kind::Away => Value::Null,
            Err(t) if t.kind == Kind::Forbidden => {
                return Err(Trouble::new(t.kind, "it was refused on the Walkman"))
            }
            Err(t) => return Err(t),
        };
        let Some(token) = said["token"].as_str() else {
            return match self.left().is_zero() {
                true => Err(Trouble::new(Kind::Other, "nobody approved it in time")),
                false => Ok(None),
            };
        };
        // Saved with the app's secrets, where `op://…` would mean another one.
        let fits = |b: u8| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b);
        if token.is_empty() || token.len() > 512 || !token.bytes().all(fits) {
            return Err(Trouble::changed("usable token"));
        }
        // The person approving chooses, and can allow more or less than asked.
        let token = Token::new(token);
        let why = match said["scopes"].as_array() {
            None => Trouble::changed("\"scopes\""),
            Some(given) => {
                let mut wanted = self.wish.scopes().iter();
                match wanted.find(|s| !given.contains(&json!(s))) {
                    None => return Ok(Some(token)),
                    Some(missing) => Trouble::new(
                        Kind::Forbidden,
                        format!("the app was not allowed to {missing}; pair again and allow it"),
                    ),
                }
            }
        };
        // nobody would know of this token, valid for 30 days
        let client = player.clone().sign_in(&player.serial, token);
        Err(match client.and_then(|c| c.sign_out()) {
            Ok(()) => why,
            Err(_) => Trouble::new(
                why.kind,
                format!("{why}. The Walkman still has this approval: withdraw it on its page"),
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::client::Client;
    use super::super::stand_in::{Fault, StandIn};
    use super::*;

    fn paired(fault: Fault, wish: Wish) -> (StandIn, Result<Option<Token>>) {
        let player = StandIn::new(fault);
        let found = Found::at(&player.address).unwrap();
        let request = ask(&found, wish).unwrap();
        assert_eq!(request.code, "12345678");
        assert_eq!(
            request.page,
            format!("http://{}/pair-agent?code=12345678", player.address)
        );
        assert_eq!(request.look(&found), Ok(None), "not approved yet");
        let second = request.look(&found);
        (player, second)
    }

    #[test]
    fn a_token_comes_once_approved() {
        for (wish, scopes) in [
            (Wish::Look, json!(["read"])),
            (Wish::Sync, json!(["read", "write", "delete"])),
        ] {
            let (player, token) = paired(Fault::None, wish);
            assert_eq!(token, Ok(Some(StandIn::token())));
            assert_eq!(player.wished(), scopes);
        }
    }

    #[test]
    fn a_refusal_is_final() {
        let (_, said) = paired(Fault::Denied, Wish::Sync);
        assert_eq!(said.unwrap_err().kind, Kind::Forbidden);
    }

    #[test]
    fn less_than_needed_is_not_taken() {
        let (player, said) = paired(Fault::FewerScopes, Wish::Sync);
        let why = said.unwrap_err();
        assert!(why.text.contains("allowed to delete"), "{why}");
        assert!(!why.text.contains("withdraw"), "{why}");
        // its token is given back
        let left = Client::storages(&player.client()).unwrap_err();
        assert_eq!(left.kind, Kind::SignedOut);
        // enough to look around
        assert!(paired(Fault::FewerScopes, Wish::Look).1.unwrap().is_some());
    }

    #[test]
    fn time_runs_out() {
        let player = StandIn::new(Fault::None);
        let found = Found::at(&player.address).unwrap();
        let mut request = ask(&found, Wish::Look).unwrap();
        assert!(!request.left().is_zero());
        request.until = Instant::now();
        assert!(request.look(&found).is_err());
    }

    #[test]
    fn a_request_does_not_show_its_secret() {
        let player = StandIn::new(Fault::None);
        let request = ask(&Found::at(&player.address).unwrap(), Wish::Look).unwrap();
        assert!(!format!("{request:?}").contains(&request.secret));
    }
}
