use axum::{
    extract::Extension,
    response::{
        IntoResponse,
        Response,
    },
    routing::{
        get,
        post,
    },
    Json,
    Router,
};
use chrono::Utc;
use hyper::{
    header::SET_COOKIE,
    HeaderMap,
    StatusCode,
};
use mysql::{
    params,
    prelude::Queryable,
    Pool,
};
use std::{
    sync::Arc,
    time::Instant,
};

use super::{
    account::{
        self,
        LinkOutcome,
        Login,
    },
    blocking,
    current_session,
    guest,
    request::allowed_origin,
    session::{
        self,
        SESSION_LIFETIME,
    },
    signature::{
        normalise_address,
        recover_address,
    },
    AuthState,
};

#[derive(serde::Deserialize)]
struct NonceRequest
{
    address: String,
}

#[derive(serde::Serialize)]
struct NonceResponse
{
    nonce: String,
    message: String,
}

#[derive(serde::Deserialize)]
struct VerifyRequest
{
    nonce: String,
    signature: String,
    /// Adds the wallet to the current account instead of logging in.
    #[serde(default)]
    link: bool,
}

#[derive(serde::Deserialize)]
struct GoogleRequest
{
    token: String,
    /// Adds the Google login to the current account instead of logging in.
    #[serde(default)]
    link: bool,
}

#[derive(serde::Serialize)]
struct ConfigResponse
{
    google_client_id: Option<String>,
    /// The browser's guest ID, or `None` if it does not have one yet.
    guest_id: Option<String>,
}

#[derive(serde::Serialize)]
struct GoogleNonceResponse
{
    nonce: String,
}

#[derive(serde::Serialize)]
struct UserResponse
{
    uid: String,
    /// `None` until the player registers a name.
    name: Option<String>,
    has_wallet: bool,
    has_google: bool,
}

pub fn router<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/auth/config", get(config))
        .route("/auth/google/nonce", post(google_nonce))
        .route("/auth/google", post(google))
        .route("/auth/nonce", post(nonce))
        .route("/auth/verify", post(verify))
        .route("/auth/me", get(me))
        .route("/auth/logout", post(logout))
}

fn find_user(pool: &Pool, uid: &str) -> mysql::Result<Option<UserResponse>>
{
    let row: Option<(String, Option<String>, bool, bool)> = pool.get_conn()?.exec_first(
        "SELECT a.uid, u.name, a.wallet IS NOT NULL, a.google_id IS NOT NULL
         FROM ACCOUNTS a LEFT JOIN USERS u ON u.id = a.uid WHERE a.uid = :uid",
        params! { "uid" => uid },
    )?;
    Ok(row.map(|(uid, name, has_wallet, has_google)| UserResponse {
        uid,
        name,
        has_wallet,
        has_google,
    }))
}

/// Logs in or links a verified login, and replaces the browser's session.
async fn finish(
    auth: &Arc<AuthState>,
    headers: &HeaderMap,
    login: Login,
    link: bool,
) -> Result<Response, StatusCode>
{
    let old_token = session::token_from(headers);
    let current = match (link, current_session(auth, headers).await?) {
        (true, None) => return Err(StatusCode::UNAUTHORIZED),
        (true, Some(session)) => Some(session.uid),
        (false, _) => None,
    };

    let result = blocking(auth, move |pool| {
        let uid = match current {
            None => account::log_in(pool, &login)?,
            Some(current) => match account::link(pool, &current, &login)? {
                LinkOutcome::Linked(uid) => uid,
                LinkOutcome::Conflict => return Ok(Err(StatusCode::CONFLICT)),
                LinkOutcome::NoAccount => return Ok(Err(StatusCode::UNAUTHORIZED)),
            },
        };
        if let Some(old_token) = old_token {
            session::revoke_session(pool, &old_token)?;
        }
        let token = session::create_session(pool, &uid, SESSION_LIFETIME)?;
        Ok(find_user(pool, &uid)?
            .map(|user| (token, user))
            .ok_or(StatusCode::UNAUTHORIZED))
    })
    .await?;
    let (token, user) = result?;

    let cookie = session::cookie(&token, SESSION_LIFETIME, auth.secure);
    Ok(([(SET_COOKIE, cookie)], Json(user)).into_response())
}

async fn config(
    Extension(auth): Extension<Arc<AuthState>>,
    headers: HeaderMap,
) -> Json<ConfigResponse>
{
    Json(ConfigResponse {
        google_client_id: auth.google.as_ref().map(|google| google.client_id.clone()),
        guest_id: guest::id_from(&headers),
    })
}

async fn google_nonce(
    Extension(auth): Extension<Arc<AuthState>>,
) -> Result<Json<GoogleNonceResponse>, StatusCode>
{
    let google = auth.google.as_ref().ok_or(StatusCode::NOT_FOUND)?;
    let nonce = google.nonces.lock().unwrap().issue(Instant::now(), |_| ());
    nonce
        .map(|nonce| Json(GoogleNonceResponse { nonce }))
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)
}

async fn google(
    Extension(auth): Extension<Arc<AuthState>>,
    headers: HeaderMap,
    Json(body): Json<GoogleRequest>,
) -> Result<Response, StatusCode>
{
    let google = auth.google.as_ref().ok_or(StatusCode::NOT_FOUND)?;
    let id = google.log_in(&body.token).await?;
    finish(&auth, &headers, Login::Google(id), body.link).await
}

async fn nonce(
    Extension(auth): Extension<Arc<AuthState>>,
    headers: HeaderMap,
    Json(body): Json<NonceRequest>,
) -> Response
{
    let Some(address) = normalise_address(&body.address) else {
        return (StatusCode::BAD_REQUEST, "Invalid wallet address.").into_response();
    };
    let Some(origin) = allowed_origin(&auth.origins, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };

    let issued =
        auth.challenges
            .lock()
            .unwrap()
            .issue(&address, origin, Instant::now(), Utc::now());
    match issued {
        Some((nonce, message)) => Json(NonceResponse { nonce, message }).into_response(),
        None => (StatusCode::SERVICE_UNAVAILABLE, "Too many pending logins.").into_response(),
    }
}

async fn verify(
    Extension(auth): Extension<Arc<AuthState>>,
    headers: HeaderMap,
    Json(body): Json<VerifyRequest>,
) -> Result<Response, StatusCode>
{
    let challenge = auth
        .challenges
        .lock()
        .unwrap()
        .consume(&body.nonce, Instant::now())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let signer = recover_address(&challenge.message, &body.signature)
        .map_err(|_| StatusCode::UNAUTHORIZED)?;
    if signer != challenge.address {
        return Err(StatusCode::UNAUTHORIZED);
    }

    finish(&auth, &headers, Login::Wallet(signer), body.link).await
}

async fn me(
    Extension(auth): Extension<Arc<AuthState>>,
    headers: HeaderMap,
) -> Result<Json<UserResponse>, StatusCode>
{
    let session = current_session(&auth, &headers)
        .await?
        .ok_or(StatusCode::UNAUTHORIZED)?;
    blocking(&auth, move |pool| find_user(pool, &session.uid))
        .await?
        .map(Json)
        .ok_or(StatusCode::UNAUTHORIZED)
}

async fn logout(
    Extension(auth): Extension<Arc<AuthState>>,
    headers: HeaderMap,
) -> Result<Response, StatusCode>
{
    if let Some(token) = session::token_from(&headers) {
        blocking(&auth, move |pool| session::revoke_session(pool, &token)).await?;
    }
    let cookie = session::cookie("", 0, auth.secure);
    Ok((StatusCode::NO_CONTENT, [(SET_COOKIE, cookie)]).into_response())
}

#[cfg(test)]
mod tests
{
    use super::*;
    use crate::{
        auth::{
            google::tests::{
                google_token,
                test_google,
            },
            player_or_guest,
            random_hex,
            request::require_origin,
            require_session,
            signature::tests::sign,
        },
        connection::apis::tests::test_pool,
    };
    use axum::{
        body::{
            to_bytes,
            Body,
        },
        http::Request,
        middleware::from_fn,
    };
    use serde_json::{
        json,
        Value,
    };
    use tower::ServiceExt;

    const ORIGIN: &str = "http://localhost:3000";

    fn app() -> Router
    {
        let auth = Arc::new(AuthState {
            pool: test_pool(),
            origins: vec![ORIGIN.to_string()],
            secure: false,
            challenges: Default::default(),
            google: Some(test_google()),
        });
        router().layer(from_fn(require_origin)).layer(Extension(auth))
    }

    /// Returns the status, the `Set-Cookie` header and the JSON body.
    async fn send(
        app: &Router,
        method: &str,
        path: &str,
        origin: &str,
        cookie: &str,
        body: Value,
    ) -> (StatusCode, String, Value)
    {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("origin", origin)
            .header("cookie", cookie)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let cookie = response
            .headers()
            .get(SET_COOKIE)
            .map(|value| value.to_str().unwrap().to_string())
            .unwrap_or_default();
        let bytes = to_bytes(response.into_body(), 65_536).await.unwrap();
        (status, cookie, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// Requests a nonce for `key`'s wallet and returns the body for `/auth/verify`.
    async fn signed_login(app: &Router, key: &[u8; 32]) -> Value
    {
        let (address, _) = sign(key, "");
        let (status, _, body) =
            send(app, "POST", "/auth/nonce", ORIGIN, "", json!({ "address": address })).await;
        assert_eq!(status, StatusCode::OK);
        let (_, signature) = sign(key, body["message"].as_str().unwrap());
        json!({ "nonce": body["nonce"], "signature": signature })
    }

    fn random_key() -> [u8; 32]
    {
        hex::decode(random_hex::<32>()).unwrap().try_into().unwrap()
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn login_restores_and_logout_revokes()
    {
        let (app, key) = (app(), random_key());
        let login = signed_login(&app, &key).await;
        let (status, set_cookie, user) =
            send(&app, "POST", "/auth/verify", ORIGIN, "", login.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(user["name"], Value::Null);
        let cookie = set_cookie.split(';').next().unwrap();

        let (status, _, me) = send(&app, "GET", "/auth/me", ORIGIN, cookie, json!({})).await;
        assert_eq!((status, &me["uid"]), (StatusCode::OK, &user["uid"]));

        // The same signature cannot be used again.
        let (status, ..) = send(&app, "POST", "/auth/verify", ORIGIN, "", login).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // A second login reaches the same account.
        let again = signed_login(&app, &key).await;
        let (_, _, second) = send(&app, "POST", "/auth/verify", ORIGIN, "", again).await;
        assert_eq!(second["uid"], user["uid"]);

        let (status, cleared, _) =
            send(&app, "POST", "/auth/logout", ORIGIN, cookie, json!({})).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(cleared.contains("Max-Age=0"));
        let (status, ..) = send(&app, "GET", "/auth/me", ORIGIN, cookie, json!({})).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn bad_logins_are_rejected()
    {
        let app = app();

        let mut login = signed_login(&app, &random_key()).await;
        login["signature"] = json!(sign(&random_key(), "something else").1);
        let (status, ..) = send(&app, "POST", "/auth/verify", ORIGIN, "", login).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, ..) =
            send(&app, "POST", "/auth/nonce", ORIGIN, "", json!({ "address": "0x12" })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (address, _) = sign(&random_key(), "");
        let body = json!({ "address": address });
        let (status, ..) =
            send(&app, "POST", "/auth/nonce", "https://evil.example", "", body).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    async fn google_login(app: &Router, sub: &str, cookie: &str, link: bool) -> (StatusCode, String, Value)
    {
        let (status, _, body) =
            send(app, "POST", "/auth/google/nonce", ORIGIN, "", json!({})).await;
        assert_eq!(status, StatusCode::OK);
        let token = google_token(sub, body["nonce"].as_str().unwrap());
        let body = json!({ "token": token, "link": link });
        send(app, "POST", "/auth/google", ORIGIN, cookie, body).await
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn google_players_can_link_a_wallet()
    {
        let (app, key, sub) = (app(), random_key(), random_hex::<10>());
        let (status, set_cookie, user) = google_login(&app, &sub, "", false).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!((&user["has_wallet"], &user["has_google"]), (&json!(false), &json!(true)));
        let old_cookie = set_cookie.split(';').next().unwrap();

        let mut login = signed_login(&app, &key).await;
        login["link"] = json!(true);
        let (status, set_cookie, linked) =
            send(&app, "POST", "/auth/verify", ORIGIN, old_cookie, login).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!((&linked["uid"], &linked["has_wallet"]), (&user["uid"], &json!(true)));

        // The old session is replaced.
        let cookie = set_cookie.split(';').next().unwrap();
        let (status, ..) = send(&app, "GET", "/auth/me", ORIGIN, old_cookie, json!({})).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, ..) = send(&app, "GET", "/auth/me", ORIGIN, cookie, json!({})).await;
        assert_eq!(status, StatusCode::OK);

        let (_, _, later) = google_login(&app, &sub, "", false).await;
        assert_eq!(later["uid"], user["uid"]);
        let (status, ..) = google_login(&app, &random_hex::<10>(), cookie, true).await;
        assert_eq!(status, StatusCode::CONFLICT);
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn google_tokens_work_once_and_linking_needs_a_session()
    {
        let app = app();
        let (_, _, body) = send(&app, "POST", "/auth/google/nonce", ORIGIN, "", json!({})).await;
        let token = google_token("1", body["nonce"].as_str().unwrap());
        for expected in [StatusCode::OK, StatusCode::UNAUTHORIZED] {
            let body = json!({ "token": token });
            let (status, ..) = send(&app, "POST", "/auth/google", ORIGIN, "", body).await;
            assert_eq!(status, expected);
        }

        let (status, set_cookie, _) = google_login(&app, "1", "", true).await;
        assert_eq!((status, set_cookie.as_str()), (StatusCode::UNAUTHORIZED, ""));
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn any_login_is_enough_and_guests_get_an_identity()
    {
        let auth = Arc::new(AuthState {
            pool: test_pool(),
            origins: Vec::new(),
            secure: false,
            challenges: Default::default(),
            google: None,
        });
        let mut headers = HeaderMap::new();
        let refused = require_session(&auth, &headers).await;
        assert_eq!(refused.unwrap_err().0, StatusCode::UNAUTHORIZED);

        let guest = player_or_guest(&auth, &headers).await.unwrap();
        let guest_cookie = guest.cookie.unwrap().split(';').next().unwrap().to_string();
        headers.insert("cookie", guest_cookie.parse().unwrap());
        let again = player_or_guest(&auth, &headers).await.unwrap();
        assert_eq!((again.uid, again.cookie), (guest.uid, None));
        assert!(require_session(&auth, &headers).await.is_err());

        for login in [
            Login::Google(random_hex::<10>()),
            Login::Wallet(format!("0x{}", random_hex::<20>())),
        ] {
            let uid = account::log_in(&auth.pool, &login).unwrap();
            let token = session::create_session(&auth.pool, &uid, 60).unwrap();
            headers.insert("cookie", format!("{guest_cookie}; session={token}").parse().unwrap());
            assert_eq!(require_session(&auth, &headers).await.unwrap(), uid);
            assert_eq!(player_or_guest(&auth, &headers).await.unwrap().uid, uid);
        }
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn google_login_can_be_turned_off()
    {
        let auth = Arc::new(AuthState {
            pool: test_pool(),
            origins: vec![ORIGIN.to_string()],
            secure: false,
            challenges: Default::default(),
            google: None,
        });
        let app = router().layer(from_fn(require_origin)).layer(Extension(auth));
        let (_, _, config) = send(&app, "GET", "/auth/config", ORIGIN, "", json!({})).await;
        assert_eq!(config, json!({ "google_client_id": null, "guest_id": null }));
        let (status, ..) = send(&app, "POST", "/auth/google/nonce", ORIGIN, "", json!({})).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
