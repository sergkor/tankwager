use axum::{
    extract::{
        ws::{
            CloseFrame,
            Message,
            WebSocket,
        },
        ConnectInfo,
        Extension,
        Path,
        Query,
        WebSocketUpgrade,
    },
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
use futures_util::{
    SinkExt,
    StreamExt,
};
use hyper::{
    header::SET_COOKIE,
    HeaderMap,
    StatusCode,
};
use rand::Rng;
use skillratings::glicko2::Glicko2Rating;
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        Mutex,
    },
    time::{
        Duration,
        Instant,
    },
};
use strum::EnumCount;
use tokio::sync::{
    mpsc::UnboundedReceiver,
    Mutex as AsyncMutex,
};

use super::{
    AcceptError,
    InviteStore,
    InviteView,
    Seat,
};
use crate::{
    auth::{
        blocking,
        current_session,
        guest,
        player_or_guest,
        request::client_ip,
        AuthState,
    },
    connection::apis::{
        DatabaseContext,
        UserData,
    },
    error,
    game::entity::components::entity_identity::TankCategories,
    randstr,
    server::{
        match_server,
        RankedRequest,
        Server,
        TankInfo,
    },
    utils::{
        config::{
            MAX_NICKNAME_LENGTH,
            PRODUCTION,
        },
        timed_mutex::AsyncTimedLock,
    },
};

pub type Invites = Arc<Mutex<InviteStore>>;

/// Close code that tells the client to join the game server named in the reason.
const MATCH_FOUND: u16 = 4069;
const CANCELLED: u16 = 4000;
/// Keeps proxies from closing a quiet connection.
const PING_INTERVAL: Duration = Duration::from_secs(20);
/// Browsers answer every ping, so silence this long means the host is gone.
const SILENCE_LIMIT: Duration = Duration::from_secs(50);
/// Accepting frees an invitation slot, so running games are limited per host address too.
const MAX_GAMES_PER_ADDRESS: usize = 5;
/// Otherwise a script could accept every public invitation and leave each host alone in a game.
const MAX_ACCEPTED_PER_ADDRESS: usize = 3;

pub type Refusal = (StatusCode, &'static str);
pub const FAILED: &str = "Something went wrong. Please try again.";

#[derive(serde::Deserialize)]
struct TankChoice
{
    identity: u8,
    build: Vec<u8>,
}

#[derive(serde::Deserialize)]
pub struct SeatRequest
{
    /// Used only by players without a registered name.
    #[serde(default)]
    name: String,
    tanks: Vec<TankChoice>,
}

#[derive(serde::Deserialize)]
struct CreateRequest
{
    #[serde(flatten)]
    seat: SeatRequest,
    listed: bool,
}

#[derive(serde::Deserialize)]
struct WaitQuery
{
    id: String,
}

#[derive(serde::Serialize)]
struct GameResponse
{
    game_id: String,
}

pub fn router<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/invites", get(list).post(create))
        .route("/invites/:id", get(show))
        .route("/invites/:id/accept", post(accept))
        .route("/invites/:id/cancel", post(cancel))
        .route("/1v1/invite", get(wait))
}

/// Adds the cookie of a new guest to a response.
fn with_cookie(cookie: Option<String>, body: impl IntoResponse) -> Response
{
    match cookie {
        Some(cookie) => ([(SET_COOKIE, cookie)], body).into_response(),
        None => body.into_response(),
    }
}

/// The player ID behind a request, if it has one. Does not create guests.
async fn known_uid(auth: &Arc<AuthState>, headers: &HeaderMap) -> Result<Option<String>, StatusCode>
{
    let session = current_session(auth, headers).await?;
    Ok(session.map(|session| session.uid).or_else(|| guest::id_from(headers)))
}

fn typed_name(name: &str) -> String
{
    let name: String = name
        .trim()
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_NICKNAME_LENGTH as usize)
        .collect();
    if name.is_empty() { "Guest".to_string() } else { name }
}

/// Checks the chosen tanks and loads the player's name and ELO.
pub async fn take_seat(
    auth: &Arc<AuthState>,
    uid: &str,
    request: SeatRequest,
) -> Result<Seat, Refusal>
{
    let tanks: Option<Vec<TankInfo>> = request
        .tanks
        .iter()
        .map(|tank| TankInfo::parse(tank.identity, &tank.build))
        .collect();
    let tanks: [TankInfo; 6] = tanks
        .and_then(|tanks| tanks.try_into().ok())
        .ok_or((StatusCode::BAD_REQUEST, "Choose six valid tanks."))?;

    let user = if guest::is_guest(uid) {
        None
    } else {
        let id = uid.to_string();
        blocking(auth, move |pool| {
            Ok(DatabaseContext::read_user(pool, &id).map_err(|e| e.to_string()))
        })
        .await
        .map_err(|status| (status, FAILED))?
        .map_err(|e| {
            error!("Could not read a player for an invitation: {}", e);
            (StatusCode::INTERNAL_SERVER_ERROR, FAILED)
        })?
    };

    let registered = user.is_some();
    let user_data = user.unwrap_or_else(|| UserData {
        id: uid.to_string(),
        name: typed_name(&request.name),
        elo: [Glicko2Rating::default(); TankCategories::COUNT - 1],
    });
    Ok(Seat { player: RankedRequest::new(tanks, user_data), registered })
}

async fn create(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(invites): Extension<Invites>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<CreateRequest>,
) -> Result<Response, Refusal>
{
    let player = player_or_guest(&auth, &headers).await.map_err(|status| (status, FAILED))?;
    let seat = take_seat(&auth, &player.uid, body.seat).await?;
    let ip = client_ip(addr.ip(), &headers, PRODUCTION);

    let now = Instant::now();
    let view: Option<InviteView> = {
        let mut invites = invites.lock().unwrap();
        let id = invites.create(seat, body.listed, ip, now);
        id.and_then(|id| invites.view(&id, Some(&player.uid), now))
    };
    let view = view.ok_or((
        StatusCode::TOO_MANY_REQUESTS,
        "There are too many open invitations. Please try again later.",
    ))?;
    Ok(with_cookie(player.cookie, Json(view)))
}

async fn list(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(invites): Extension<Invites>,
    headers: HeaderMap,
) -> Result<Json<Vec<InviteView>>, StatusCode>
{
    let uid = known_uid(&auth, &headers).await?;
    let games = invites.lock().unwrap().open_games(uid.as_deref(), Instant::now());
    Ok(Json(games))
}

async fn show(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(invites): Extension<Invites>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<InviteView>, StatusCode>
{
    let uid = known_uid(&auth, &headers).await?;
    let view = invites.lock().unwrap().view(&id, uid.as_deref(), Instant::now());
    view.map(Json).ok_or(StatusCode::NOT_FOUND)
}

async fn accept(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(invites): Extension<Invites>,
    Extension(server): Extension<Arc<AsyncMutex<Server>>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<SeatRequest>,
) -> Result<Response, Refusal>
{
    let player = player_or_guest(&auth, &headers).await.map_err(|status| (status, FAILED))?;
    let opponent = take_seat(&auth, &player.uid, body).await?;
    let opponent_ip = Some(client_ip(addr.ip(), &headers, PRODUCTION));

    // Nothing may be awaited once the invitation is taken: a dropped request would use it up
    // without creating a game. So the game lock comes first, and the invite lock is taken inside
    // it. Never take them the other way round.
    let mut full_server = server.lock_with_timeout().await;
    let mut invites = invites.lock().unwrap();

    let host_ip = invites.host_address(&id).map(str::to_string);
    if host_ip.is_some() {
        // Only sandboxes have a host ID, and only free games have these addresses.
        let free_games = || full_server.game_servers.values().filter(|game| game.host_uid.is_none());
        if free_games().filter(|game| game.host_ip == host_ip).count() >= MAX_GAMES_PER_ADDRESS {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                "There are too many free games from this network. Please try again later.",
            ));
        }
        let accepted = free_games().filter(|game| game.opponent_ip == opponent_ip).count();
        if accepted >= MAX_ACCEPTED_PER_ADDRESS {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                "Too many free games were joined from your network. Please try again later.",
            ));
        }
    }

    let game_id = randstr!(16);
    let accepted = invites.accept(&id, &player.uid, &game_id, Instant::now());
    let accepted = accepted.map_err(|e| match e {
        AcceptError::NotFound => (
            StatusCode::NOT_FOUND,
            "This invitation was already accepted, or it has expired.",
        ),
        AcceptError::OwnInvite => (StatusCode::CONFLICT, "You cannot accept your own invitation."),
        AcceptError::HostAway => (
            StatusCode::CONFLICT,
            "The host is away. Please try again in a moment.",
        ),
    })?;

    let mut game_server = match_server([accepted.host.player, opponent.player], false);
    game_server.host_ip = host_ip;
    game_server.opponent_ip = opponent_ip;
    full_server.game_servers.insert(game_id.clone(), game_server);
    // If the host is gone, they can still get the game ID by waiting again soon. If they do not
    // return, the opponent wins by default, as in ranked games.
    let _ = accepted.notify.send(game_id.clone());
    Ok(with_cookie(player.cookie, Json(GameResponse { game_id })))
}

async fn cancel(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(invites): Extension<Invites>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, StatusCode>
{
    let uid = known_uid(&auth, &headers).await?.ok_or(StatusCode::NOT_FOUND)?;
    let cancelled = invites.lock().unwrap().cancel(&id, &uid);
    if cancelled { Ok(StatusCode::NO_CONTENT) } else { Err(StatusCode::NOT_FOUND) }
}

async fn wait(
    ws: WebSocketUpgrade,
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(invites): Extension<Invites>,
    headers: HeaderMap,
    Query(WaitQuery { id }): Query<WaitQuery>,
) -> Result<Response, StatusCode>
{
    let uid = known_uid(&auth, &headers).await?.ok_or(StatusCode::NOT_FOUND)?;
    let games = invites.lock().unwrap().wait(&id, &uid, Instant::now());
    let games = games.ok_or(StatusCode::NOT_FOUND)?;
    Ok(ws.on_upgrade(move |socket| async move {
        hold(socket, games).await;
        invites.lock().unwrap().left(&id, Instant::now());
    }))
}

/// Keeps the host's connection open until somebody accepts, or the host leaves or cancels.
pub async fn hold(socket: WebSocket, mut games: UnboundedReceiver<String>)
{
    let (mut sender, mut incoming) = socket.split();
    let mut ping = tokio::time::interval(PING_INTERVAL);
    let mut last_heard = Instant::now();

    loop {
        tokio::select! {
            game = games.recv() => {
                let (code, reason) = match game {
                    Some(id) => (MATCH_FOUND, id),
                    None => (CANCELLED, "This invitation was cancelled or opened in another tab.".to_string()),
                };
                let frame = CloseFrame { code, reason: reason.into() };
                let _ = sender.send(Message::Close(Some(frame))).await;
                return;
            }
            message = incoming.next() => match message {
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                Some(Ok(_)) => last_heard = Instant::now(),
            },
            _ = ping.tick() => {
                let silent = last_heard.elapsed() > SILENCE_LIMIT;
                if silent || sender.send(Message::Ping(Vec::new())).await.is_err() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests
{
    use super::*;
    use crate::{
        auth::{
            account::{
                self,
                Login,
            },
            random_hex,
            session,
        },
        connection::apis::tests::test_pool,
        game::{
            entity::components::entity_identity::EntityIdentityIds,
            server::{
                GameMode,
                GameServer,
                GameServerConfig,
            },
        },
        server::tests::{
            test_player,
            test_ws_server,
        },
    };
    use axum::{
        body::{
            to_bytes,
            Body,
        },
        http::Request,
    };
    use serde_json::{
        json,
        Value,
    };
    use std::collections::HashMap;
    use tokio::{
        io::{
            AsyncReadExt,
            AsyncWriteExt,
        },
        net::{
            TcpListener,
            TcpStream,
        },
        sync::mpsc::error::TryRecvError,
    };
    use tower::ServiceExt;

    #[derive(Clone)]
    struct App
    {
        router: Router,
        invites: Invites,
        server: Arc<AsyncMutex<Server>>,
        /// Where requests come from.
        address: [u8; 4],
    }

    impl App
    {
        /// The same server, reached from another network.
        fn from_address(&self, address: [u8; 4]) -> App
        {
            App { address, ..self.clone() }
        }
    }

    fn app() -> App
    {
        let auth = Arc::new(AuthState {
            pool: test_pool(),
            origins: Vec::new(),
            secure: false,
            challenges: Default::default(),
            google: None,
        });
        let invites = Invites::default();
        let server = Arc::new(AsyncMutex::new(Server {
            ws_server: test_ws_server(),
            game_servers: HashMap::new(),
        }));
        let router = router()
            .layer(Extension(auth))
            .layer(Extension(invites.clone()))
            .layer(Extension(server.clone()));
        App { router, invites, server, address: [192, 0, 2, 1] }
    }

    /// Returns the status, the new cookie and the JSON body.
    async fn send(
        app: &App,
        method: &str,
        path: &str,
        cookie: &str,
        body: Value,
    ) -> (StatusCode, String, Value)
    {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("cookie", cookie)
            .header("content-type", "application/json")
            .extension(ConnectInfo(SocketAddr::from((app.address, 1000))))
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = app.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let cookie = response
            .headers()
            .get(SET_COOKIE)
            .and_then(|value| value.to_str().unwrap().split(';').next())
            .unwrap_or_default()
            .to_string();
        let bytes = to_bytes(response.into_body(), 65_536).await.unwrap();
        let body = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        (status, cookie, body)
    }

    /// Opens an invitation and waits on it, like a host's browser.
    async fn waiting_host(app: &App) -> (String, UnboundedReceiver<String>)
    {
        let (status, cookie, invite) = send(app, "POST", "/invites", "", seat("host")).await;
        assert_eq!(status, StatusCode::OK);
        let id = invite["id"].as_str().unwrap().to_string();
        let mut headers = HeaderMap::new();
        headers.insert("cookie", cookie.parse().unwrap());
        let uid = guest::id_from(&headers).unwrap();
        let games = app.invites.lock().unwrap().wait(&id, &uid, Instant::now()).unwrap();
        (id, games)
    }

    fn seat(name: &str) -> Value
    {
        let tank = json!({ "identity": EntityIdentityIds::BasicTank as u8, "build": [0, 0, 0, 0, 0, 0, 0, 0, 0] });
        json!({ "name": name, "tanks": vec![tank; 6], "listed": true })
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn two_guests_can_start_an_unrated_game()
    {
        let app = app();
        let (status, host_cookie, invite) =
            send(&app, "POST", "/invites", "", seat("  a name that is too long  ")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!((&invite["host_name"], &invite["host_elo"]), (&json!("a name that is "), &Value::Null));
        assert!(host_cookie.starts_with("guest="));

        let id = invite["id"].as_str().unwrap();
        let path = format!("/invites/{id}");
        let accept = format!("{path}/accept");
        let (_, _, mine) = send(&app, "GET", &path, &host_cookie, json!({})).await;
        assert_eq!(mine["mine"], json!(true));

        // Nobody can join until the host waits.
        let (status, ..) = send(&app, "POST", &accept, "", seat("b")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (_, _, list) = send(&app, "GET", "/invites", "", json!({})).await;
        assert_eq!(list, json!([]));

        let mut headers = HeaderMap::new();
        headers.insert("cookie", host_cookie.parse().unwrap());
        let host_uid = guest::id_from(&headers).unwrap();
        let mut games = app.invites.lock().unwrap().wait(id, &host_uid, Instant::now()).unwrap();
        let (_, _, list) = send(&app, "GET", "/invites", "", json!({})).await;
        assert_eq!((&list[0]["id"], &list[0]["mine"]), (&json!(id), &json!(false)));

        let (status, ..) = send(&app, "POST", &accept, &host_cookie, seat("a")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, guest_cookie, game) = send(&app, "POST", &accept, "", seat("")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(guest_cookie.starts_with("guest="));
        assert_eq!(json!(games.try_recv().unwrap()), game["game_id"]);

        let full_server = app.server.lock().await;
        let game_server = &full_server.game_servers[game["game_id"].as_str().unwrap()];
        assert!(!game_server.rated && game_server.config.private);
        assert!(game_server.config.allowed_uids.contains(&host_uid));
        drop(full_server);

        let (status, ..) = send(&app, "POST", &accept, "", seat("c")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn registered_players_show_their_name_and_elo()
    {
        let app = app();
        let pool = test_pool();
        let uid = account::log_in(&pool, &Login::Google(random_hex::<10>())).unwrap();
        let cookie = format!("session={}", session::create_session(&pool, &uid, 60).unwrap());

        let (_, _, before) = send(&app, "POST", "/invites", &cookie, seat("typed")).await;
        assert_eq!((&before["host_name"], &before["host_elo"]), (&json!("typed"), &Value::Null));

        let name = random_hex::<6>();
        assert!(DatabaseContext::register_name(&pool, &uid, &name).unwrap());
        let (_, _, after) = send(&app, "POST", "/invites", &cookie, seat("typed")).await;
        assert_eq!((&after["host_name"], &after["host_elo"]), (&json!(name), &json!(1500)));
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn bad_requests_are_refused_and_only_hosts_cancel()
    {
        let app = app();
        let mut bad = seat("a");
        bad["tanks"][5]["build"] = json!([9, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(send(&app, "POST", "/invites", "", bad).await.0, StatusCode::BAD_REQUEST);
        let mut bad = seat("a");
        bad["tanks"].as_array_mut().unwrap().pop();
        assert_eq!(send(&app, "POST", "/invites", "", bad).await.0, StatusCode::BAD_REQUEST);

        let (_, cookie, invite) = send(&app, "POST", "/invites", "", seat("a")).await;
        let path = format!("/invites/{}", invite["id"].as_str().unwrap());
        let cancel = format!("{path}/cancel");
        assert_eq!(send(&app, "POST", &cancel, "", json!({})).await.0, StatusCode::NOT_FOUND);
        assert_eq!(send(&app, "POST", &cancel, &cookie, json!({})).await.0, StatusCode::NO_CONTENT);
        assert_eq!(send(&app, "GET", &path, "", json!({})).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn a_dropped_accept_leaves_the_invitation_open()
    {
        let app = app();
        let (id, mut games) = waiting_host(&app).await;
        let accept = format!("/invites/{id}/accept");

        // The opponent gives up while the game loop holds the lock.
        let busy = app.server.lock().await;
        let request = send(&app, "POST", &accept, "", seat("a"));
        assert!(tokio::time::timeout(Duration::from_millis(200), request).await.is_err());
        drop(busy);

        assert_eq!(games.try_recv(), Err(TryRecvError::Empty));
        let (status, _, game) = send(&app, "POST", &accept, "", seat("b")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json!(games.try_recv().unwrap()), game["game_id"]);
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn one_address_hosts_at_most_five_free_games()
    {
        let app = app();
        // A sandbox from the same address does not count.
        let config = GameServerConfig {
            arena_size: 2500.0,
            wanted_shape_count: 0,
            disabled_flags: Vec::new(),
            game_mode: GameMode::Sandbox,
            private: false,
            max_players: 50,
            allowed_uids: Vec::new(),
            bot_count: 0,
        };
        let mut sandbox = GameServer::new(config, Some("guest:sandbox".to_string()));
        sandbox.host_ip = Some("192.0.2.1".to_string());
        app.server.lock().await.game_servers.insert("sandbox".to_string(), sandbox);

        // Opponents have a limit of their own, so each comes from another address.
        for i in 0..MAX_GAMES_PER_ADDRESS as u8 {
            let (id, _games) = waiting_host(&app).await;
            let accept = format!("/invites/{id}/accept");
            let opponent = app.from_address([198, 51, 100, i]);
            assert_eq!(send(&opponent, "POST", &accept, "", seat("a")).await.0, StatusCode::OK);
        }

        let (id, mut games) = waiting_host(&app).await;
        let accept = format!("/invites/{id}/accept");
        let (status, _, message) = send(&app, "POST", &accept, "", seat("a")).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            message,
            json!("There are too many free games from this network. Please try again later.")
        );
        assert_eq!(games.try_recv(), Err(TryRecvError::Empty));
        let (_, _, view) = send(&app, "GET", &format!("/invites/{id}"), "", json!({})).await;
        assert_eq!(view["host_online"], json!(true));

        // The limit follows the host's address, not the opponent's.
        let elsewhere = Seat { player: test_player("guest:elsewhere"), registered: false };
        let (id, _games) = {
            let mut invites = app.invites.lock().unwrap();
            let now = Instant::now();
            let id = invites.create(elsewhere, false, "192.0.2.2".to_string(), now).unwrap();
            let games = invites.wait(&id, "guest:elsewhere", now).unwrap();
            (id, games)
        };
        let accept = format!("/invites/{id}/accept");
        assert_eq!(send(&app, "POST", &accept, "", seat("a")).await.0, StatusCode::OK);
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn one_address_accepts_at_most_three_free_games()
    {
        let app = app();
        // Ranked games do not count.
        let ranked = match_server([test_player("a"), test_player("b")], true);
        app.server.lock().await.game_servers.insert("ranked".to_string(), ranked);

        // Every host has an address of its own, so only the opponents' limit applies.
        let host = |i| app.from_address([198, 51, 100, i]);
        for i in 0..MAX_ACCEPTED_PER_ADDRESS as u8 {
            let (id, _games) = waiting_host(&host(i)).await;
            let accept = format!("/invites/{id}/accept");
            assert_eq!(send(&app, "POST", &accept, "", seat("a")).await.0, StatusCode::OK);
        }

        let (id, mut games) = waiting_host(&host(MAX_ACCEPTED_PER_ADDRESS as u8)).await;
        let accept = format!("/invites/{id}/accept");
        let (status, _, message) = send(&app, "POST", &accept, "", seat("a")).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            message,
            json!("Too many free games were joined from your network. Please try again later.")
        );

        // The invitation stays open, and somebody else can take it.
        assert_eq!(games.try_recv(), Err(TryRecvError::Empty));
        let elsewhere = app.from_address([192, 0, 2, 2]);
        let (status, _, game) = send(&elsewhere, "POST", &accept, "", seat("b")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json!(games.try_recv().unwrap()), game["game_id"]);
    }

    /// Opens the waiting WebSocket over a real connection. Returns the HTTP status, and the close
    /// code and reason if it was accepted.
    async fn open_waiting(address: SocketAddr, id: &str, cookie: &str) -> (u16, Option<(u16, String)>)
    {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let request = format!(
            "GET /1v1/invite?id={id} HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\n\
            Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
            Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();

        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await.unwrap());
        }
        let status = String::from_utf8(head).unwrap()[9..12].parse().unwrap();
        if status != 101 {
            return (status, None);
        }
        // The server's frames are short and unmasked: a type, a length and the content.
        loop {
            let kind = stream.read_u8().await.unwrap();
            let mut content = vec![0; stream.read_u8().await.unwrap() as usize];
            stream.read_exact(&mut content).await.unwrap();
            if kind == 0x88 {
                let code = u16::from_be_bytes([content[0], content[1]]);
                return (status, Some((code, String::from_utf8(content.split_off(2)).unwrap())));
            }
        }
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn a_returning_host_is_sent_to_the_game()
    {
        let app = app();
        let (_, host_cookie, invite) = send(&app, "POST", "/invites", "", seat("host")).await;
        let id = invite["id"].as_str().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("cookie", host_cookie.parse().unwrap());
        let host_uid = guest::id_from(&headers).unwrap();
        // The server still believes in this connection.
        let _dead = app.invites.lock().unwrap().wait(id, &host_uid, Instant::now()).unwrap();

        let path = format!("/invites/{id}");
        let (status, guest_cookie, game) =
            send(&app, "POST", &format!("{path}/accept"), "", seat("a")).await;
        assert_eq!(status, StatusCode::OK);
        let game_id = game["game_id"].as_str().unwrap().to_string();

        // The page asks for the invitation first, for example after a reload.
        let (status, _, view) = send(&app, "GET", &path, &host_cookie, json!({})).await;
        assert_eq!((status, &view["mine"]), (StatusCode::OK, &json!(true)));
        assert!(!view.to_string().contains(&game_id));
        let (status, ..) = send(&app, "GET", &path, &guest_cookie, json!({})).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let router = app.router.clone();
        let serving = tokio::spawn(async move { axum::serve(listener, router).await });
        let limit = Duration::from_secs(5);
        let host = tokio::time::timeout(limit, open_waiting(address, id, &host_cookie)).await;
        assert_eq!(host.unwrap(), (101, Some((MATCH_FOUND, game_id))));
        for cookie in [guest_cookie.as_str(), ""] {
            let other = tokio::time::timeout(limit, open_waiting(address, id, cookie)).await;
            assert_eq!(other.unwrap(), (404, None));
        }
        serving.abort();
    }
}
