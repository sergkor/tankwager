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
        Login,
    },
    blocking,
    current_uid,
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
}

#[derive(serde::Serialize)]
struct UserResponse
{
    uid: String,
    /// `None` until the player registers a name.
    name: Option<String>,
}

pub fn router<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/auth/nonce", post(nonce))
        .route("/auth/verify", post(verify))
        .route("/auth/me", get(me))
        .route("/auth/logout", post(logout))
}

fn find_name(pool: &Pool, uid: &str) -> mysql::Result<Option<String>>
{
    pool.get_conn()?
        .exec_first("SELECT name FROM USERS WHERE id = :uid", params! { "uid" => uid })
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

    let (token, user) = blocking(&auth, move |pool| {
        let uid = account::log_in(pool, &Login::Wallet(signer))?;
        let token = session::create_session(pool, &uid, SESSION_LIFETIME)?;
        let name = find_name(pool, &uid)?;
        Ok((token, UserResponse { uid, name }))
    })
    .await?;

    let cookie = session::cookie(&token, SESSION_LIFETIME, auth.secure);
    Ok(([(SET_COOKIE, cookie)], Json(user)).into_response())
}

async fn me(
    Extension(auth): Extension<Arc<AuthState>>,
    headers: HeaderMap,
) -> Result<Json<UserResponse>, StatusCode>
{
    let uid = current_uid(&auth, &headers)
        .await?
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let user = blocking(&auth, move |pool| {
        let name = find_name(pool, &uid)?;
        Ok(UserResponse { uid, name })
    })
    .await?;
    Ok(Json(user))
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
            random_hex,
            request::require_origin,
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
}
