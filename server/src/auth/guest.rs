use hyper::HeaderMap;
use sha2::{
    Digest,
    Sha256,
};

use super::{
    random_hex,
    session::{
        build_cookie,
        cookie_value,
        SESSION_LIFETIME,
    },
};

const COOKIE_NAME: &str = "guest";
/// Account IDs are plain hex, so a guest can never have the ID of an account.
const PREFIX: &str = "guest:";

/// Other players see this ID. It does not reveal the token that proves it.
fn public_id(token: &str) -> String
{
    let hash = hex::encode(Sha256::digest(token.as_bytes()));
    format!("{PREFIX}{}", &hash[..32])
}

/// The guest ID of a request, if the browser already has one.
pub fn id_from(headers: &HeaderMap) -> Option<String>
{
    cookie_value(headers, COOKIE_NAME)
        .filter(|token| token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(|token| public_id(&token))
}

/// Creates a guest. Returns their ID and the `Set-Cookie` value that proves it.
pub fn issue(secure: bool) -> (String, String)
{
    let token = random_hex::<32>();
    let cookie = build_cookie(COOKIE_NAME, &token, SESSION_LIFETIME, secure);
    (public_id(&token), cookie)
}

pub fn is_guest(uid: &str) -> bool
{
    uid.starts_with(PREFIX)
}

#[cfg(test)]
mod tests
{
    use super::*;

    #[test]
    fn guests_keep_their_id_without_revealing_the_token()
    {
        let (id, cookie) = issue(true);
        assert!(is_guest(&id));
        assert!(!is_guest(&random_hex::<16>()));
        assert!(cookie.contains("HttpOnly; SameSite=Strict") && cookie.ends_with("; Secure"));

        let pair = cookie.split(';').next().unwrap();
        let token = pair.strip_prefix("guest=").unwrap();
        assert!(!id.contains(token) && !token.contains(id.strip_prefix(PREFIX).unwrap()));

        let mut headers = HeaderMap::new();
        assert_eq!(id_from(&headers), None);
        headers.insert("cookie", format!("session=abc; {pair}").parse().unwrap());
        assert_eq!(id_from(&headers), Some(id));
        headers.insert("cookie", "guest=short".parse().unwrap());
        assert_eq!(id_from(&headers), None);
    }
}
