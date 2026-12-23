use axum::{
    extract::Request,
    middleware::Next,
    response::{
        IntoResponse,
        Response,
    },
    Extension,
};
use hyper::{
    header::{
        ORIGIN,
        UPGRADE,
    },
    HeaderMap,
    Method,
    StatusCode,
};
use std::{
    net::IpAddr,
    sync::Arc,
};

use super::AuthState;

/// Parses the comma-separated `ALLOWED_ORIGINS` setting.
pub fn parse_origins(setting: &str) -> Vec<String>
{
    setting
        .split(',')
        .map(|origin| origin.trim().trim_end_matches('/').to_string())
        .filter(|origin| !origin.is_empty())
        .collect()
}

/// Returns the entry of `allowed` that matches the request's `Origin` header.
pub fn allowed_origin<'a>(allowed: &'a [String], headers: &HeaderMap) -> Option<&'a String>
{
    let origin = headers.get(ORIGIN)?.to_str().ok()?;
    allowed.iter().find(|entry| *entry == origin)
}

/// Blocks requests other websites make on behalf of a logged-in player.
/// Browsers always send `Origin` on WebSocket handshakes and POST requests.
pub async fn require_origin(
    Extension(auth): Extension<Arc<AuthState>>,
    request: Request,
    next: Next,
) -> Response
{
    let headers = request.headers();
    let must_have_origin = request.method() == Method::POST || headers.contains_key(UPGRADE);
    let has_origin = headers.contains_key(ORIGIN);

    if (must_have_origin || has_origin) && allowed_origin(&auth.origins, headers).is_none() {
        return (StatusCode::FORBIDDEN, "This origin is not allowed.").into_response();
    }
    next.run(request).await
}

/// The player's IP. `X-Real-IP` is trusted only from a reverse proxy on this machine.
pub fn client_ip(peer: IpAddr, headers: &HeaderMap, production: bool) -> String
{
    let forwarded = headers
        .get("x-real-ip")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<IpAddr>().ok());

    match forwarded {
        Some(ip) if production && peer.is_loopback() => ip.to_string(),
        _ => peer.to_string(),
    }
}

#[cfg(test)]
mod tests
{
    use super::*;

    #[test]
    fn only_listed_origins_match()
    {
        let allowed = parse_origins("https://play.example/, http://localhost:3000");
        assert_eq!(allowed, ["https://play.example", "http://localhost:3000"]);

        let mut headers = HeaderMap::new();
        assert_eq!(allowed_origin(&allowed, &headers), None);
        for (origin, ok) in [
            ("https://play.example", true),
            ("http://play.example", false),
            ("https://play.example.evil.com", false),
            ("null", false),
        ] {
            headers.insert(ORIGIN, origin.parse().unwrap());
            assert_eq!(allowed_origin(&allowed, &headers).is_some(), ok, "{origin}");
        }
    }

    #[test]
    fn real_ip_is_trusted_only_from_the_local_proxy()
    {
        let proxy: IpAddr = "127.0.0.1".parse().unwrap();
        let stranger: IpAddr = "203.0.113.9".parse().unwrap();
        let mut headers = HeaderMap::new();
        assert_eq!(client_ip(proxy, &headers, true), "127.0.0.1");

        headers.insert("x-real-ip", "198.51.100.7".parse().unwrap());
        assert_eq!(client_ip(proxy, &headers, true), "198.51.100.7");
        assert_eq!(client_ip(stranger, &headers, true), "203.0.113.9");
        assert_eq!(client_ip(proxy, &headers, false), "127.0.0.1");

        headers.insert("x-real-ip", "garbage".parse().unwrap());
        assert_eq!(client_ip(proxy, &headers, true), "127.0.0.1");
    }
}
