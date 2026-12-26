use axum::{
    body::Body,
    extract::{
        self,
        ws::{
            CloseFrame,
            Message,
            WebSocket,
        },
        ConnectInfo,
        Query,
        Request,
        State,
        WebSocketUpgrade,
    },
    middleware::Next,
    response::{
        IntoResponse,
        Response,
    },
    Extension,
    Json,
    Router,
};
use axum_extra::{
    headers::{
        Upgrade,
        UserAgent,
    },
    TypedHeader,
};
use bichannel::Channel;
use bytes::Bytes;
use futures_util::{
    stream::SplitSink,
    Future,
    SinkExt,
};
use hyper::{
    header::{
        HeaderValue,
        CONTENT_TYPE,
        SET_COOKIE,
    },
    HeaderMap,
    Method,
    StatusCode,
};
use rand::Rng;
use skillratings::glicko2::Glicko2Rating;
use std::{
    borrow::Borrow,
    cell::RefCell,
    collections::{
        BTreeSet,
        HashMap,
    },
    error::Error,
    net::{
        IpAddr,
        SocketAddr,
    },
    pin::Pin,
    rc::Rc,
    sync::{
        atomic::AtomicU32,
        Arc,
        Mutex,
    },
    time::{
        Duration,
        Instant,
    },
};
use strum::EnumCount;
use tokio::sync::Mutex as AsyncMutex;

use crate::{
    auth::{
        self,
        current_session,
        google::{
            self,
            Google,
        },
        guest,
        optional_setting,
        player_or_guest,
        request::{
            client_ip,
            parse_origins,
            require_origin,
        },
        require_session,
        session,
        AuthState,
    },
    connection::{
        apis::{
            DatabaseContext,
            LeaderboardEntry,
            UserData,
        },
        packets::{
            Inputs,
            UpgradeStats,
        },
        wss::{
            self,
            PlayerConnection,
            WebSocketClient,
        },
    },
    debug,
    error,
    game::{
        self,
        entity::{
            base_entity::{
                GenericEntity,
                GenericEntityHelpers,
            },
            components::entity_identity::{
                get_score_from_level,
                EntityIdentity,
                EntityIdentityIds,
                TankCategories,
            },
            shape_entity::{
                ShapeEntity,
                ShapeType,
            },
            tank_entity::{
                self,
                TankEntity,
            },
        },
        server::{
            ArenaState,
            GameMode,
            GameServer,
            GameServerConfig,
        },
    },
    invites,
    physics::vec2::Vec2,
    pots::{
        self,
        routes::PotsExtension,
        settler::Settler,
        Pots,
    },
    randf,
    randstr,
    seconds_to_ticks,
    utils::{
        self,
        config::{
            self,
            DISCONNECT_TIMEOUT,
            PRODUCTION,
        },
        timed_mutex::AsyncTimedLock,
    },
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TankInfo
{
    pub identity: EntityIdentityIds,
    pub build: [u8; UpgradeStats::COUNT],
}

#[derive(PartialEq, Debug, Clone)]
pub struct RankedRequest
{
    pub tanks: [TankInfo; 6],
    pub score_1v1: i32,
    pub identity_idx: i32,
    pub user_data: UserData,
}

impl TankInfo
{
    /// Checks a tank and build chosen by a player.
    pub fn parse(identity: u8, build: &[u8]) -> Option<TankInfo>
    {
        let id: EntityIdentityIds = identity.try_into().ok()?;
        let identity: EntityIdentity = id.try_into().ok()?;
        let build: [u8; UpgradeStats::COUNT] = build.try_into().ok()?;

        let within_limits = build
            .iter()
            .zip(identity.max_stat_investments)
            .all(|(stat, max)| *stat <= max);
        let points: u32 = build.iter().map(|stat| *stat as u32).sum();
        let legal = identity.category != TankCategories::Illegal && within_limits && points <= 33;
        legal.then_some(TankInfo { identity: id, build })
    }
}

impl RankedRequest
{
    pub fn new(tanks: [TankInfo; 6], user_data: UserData) -> Self
    {
        RankedRequest {
            tanks,
            score_1v1: 0,
            identity_idx: 0,
            user_data,
        }
    }

    /// The player's average rating over the categories of their chosen tanks.
    pub fn elo(&self) -> f64
    {
        let rating = |tank: &TankInfo| {
            let identity: EntityIdentity = tank.identity.try_into().unwrap();
            self.user_data.elo[identity.category as usize].rating
        };
        self.tanks.iter().map(rating).sum::<f64>() / self.tanks.len() as f64
    }
}

/// Creates the arena for a 1v1. Only rated games change ELO.
pub fn match_server(players: [RankedRequest; 2], rated: bool) -> GameServer
{
    let players: HashMap<String, RankedRequest> = players
        .into_iter()
        .map(|player| (player.user_data.id.clone(), player))
        .collect();
    let config = GameServerConfig {
        arena_size: 2500.0,
        wanted_shape_count: 0,
        disabled_flags: vec![Inputs::LevelUp, Inputs::SwitchTank, Inputs::GodMode],
        private: true,
        max_players: 2,
        allowed_uids: players.keys().cloned().collect(),
        game_mode: GameMode::Ranked(players),
        bot_count: 0,
    };
    let mut game_server = GameServer::new(config, None);
    game_server.rated = rated;
    game_server
}

/// A struct representing the WebSocket Server.
pub struct WebSocketServer
{
    /// A vector of every scoringg websocket client.
    pub ws_clients: HashMap<isize, WebSocketClient>,
    /// The ticks the websocket server has done.
    pub ticks: usize,
    /// An upwards counter for the WebSocket client ID.
    pub counter: isize,
    /// The database context.
    pub db: DatabaseContext,
    /// A vector of every ranked WebSocket client waiting for a match.
    pub ranked_clients: Arc<AsyncMutex<HashMap<String, SplitSink<WebSocket, Message>>>>,
    /// A vector of ranked requests.
    pub ranked_requests: HashMap<String, RankedRequest>,
}

/// A struct representing the servers in one struct.
pub struct Server
{
    pub ws_server: WebSocketServer,
    pub game_servers: HashMap<String, GameServer>,
}

#[derive(serde::Deserialize)]
struct RequestQueryParams
{
    id: String,
}

#[derive(serde::Serialize, Debug)]
struct ServerInfo
{
    pub id: String,
    pub gamemode: String,
    pub player_count: u32,
    pub private: bool,
    pub host: Option<String>,
}

impl WebSocketServer
{
    pub async fn new() -> Self
    {
        Self {
            ws_clients: HashMap::with_capacity(100),
            counter: 0,
            ticks: 0,
            db: DatabaseContext::new(),
            ranked_clients: Arc::new(AsyncMutex::new(HashMap::with_capacity(20))),
            ranked_requests: HashMap::with_capacity(20),
        }
    }

    pub async fn tick(&mut self, game_servers: &mut HashMap<String, GameServer>)
    {
        self.ticks += 1;

        let mut deletions: Vec<String> = Vec::new();

        for (uid, request) in self.ranked_requests.iter() {
            if deletions.contains(uid) {
                continue;
            }

            let avg_elo = request.elo();

            let (mut other_uid, mut other_elo) = (String::new(), 0.0);

            for (uid2, request2) in self.ranked_requests.iter() {
                let mut opp_elo = 0.0;
                for tank in request.tanks.iter() {
                    let entity_identity: EntityIdentity = tank.identity.try_into().unwrap();
                    opp_elo += request2.user_data.elo[entity_identity.category as usize].rating;
                }
                opp_elo /= 6.0;

                if uid != uid2 && ((avg_elo - opp_elo).abs() < other_elo || other_elo == 0.0) {
                    other_elo = opp_elo;
                    other_uid.clone_from(uid2);
                }
            }

            if other_elo != 0.0 {
                let players = [
                    request.clone(),
                    self.ranked_requests.get(&other_uid).unwrap().clone(),
                ];

                deletions.push(uid.clone());
                deletions.push(other_uid.clone());

                let id = randstr!(16);
                game_servers.insert(id.clone(), match_server(players, true));

                let mut ranked_clients = self.ranked_clients.lock().await;
                {
                    let sender = ranked_clients.get_mut(uid).unwrap();
                    let _ = sender
                        .send(Message::Close(Some(CloseFrame {
                            code: 4069,
                            reason: id.clone().into(),
                        })))
                        .await;
                }

                {
                    let sender2 = ranked_clients.get_mut(&other_uid).unwrap();
                    let _ = sender2
                        .send(Message::Close(Some(CloseFrame {
                            code: 4069,
                            reason: id.into(),
                        })))
                        .await;
                }
            }
        }

        for deletion in deletions.into_iter() {
            self.ranked_requests.remove(&deletion);
        }

        let mut deletions: BTreeSet<_> = BTreeSet::new();

        for (i, client) in self.ws_clients.iter_mut() {
            if let Some(game_server) = game_servers.get_mut(&client.game_server) {
                if client.close.0
                    && let Some(sender) = client.sender.as_mut()
                {
                    let _ = sender.close().await;
                    client.sender = None;
                    deletions.insert(std::cmp::Reverse(*i));

                    if client.close.1 {
                        game_server
                            .banned_connections
                            .push(client.connection.clone());
                    }
                } else if let Some(entity_id) = client.entity_id
                    && let Some(tank) = game_server.entities.get(&entity_id)
                    && let GenericEntity::Tank(tank) = &mut *tank.borrow_mut()
                {
                    let sender = client.sender.as_mut().unwrap();
                    while let Some(packet) = tank.packets.pop() {
                        let _ = sender.send(Message::Binary(packet.into())).await;
                    }
                }
            } else if let Some(sender) = client.sender.as_mut() {
                let _ = sender.close().await;
                client.sender = None;
                deletions.insert(std::cmp::Reverse(*i));
            }
        }

        for deletion in deletions.into_iter() {
            self.ws_clients.remove(&deletion.0);
        }
    }
}

async fn connect_1v1_client(
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    State((server, _)): State<(Arc<AsyncMutex<Server>>, Arc<Mutex<Vec<ServerInfo>>>)>,
    Extension(auth): Extension<Arc<AuthState>>,
    query: Query<RequestQueryParams>,
    req: Request<Body>,
) -> impl IntoResponse
{
    debug!("A client is connecting...");

    let uri = req.uri().to_string();
    let id = query.0.id;

    let uid = match require_session(&auth, &headers).await {
        Ok(uid) => uid,
        Err(refusal) => return refusal.into_response(),
    };

    ws.on_upgrade(move |socket| wss::incoming_1v1_connection(socket, server.clone(), uid))
}

async fn connect_scoring_client(
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    user_agent: Option<TypedHeader<UserAgent>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    State((server, _)): State<(Arc<AsyncMutex<Server>>, Arc<Mutex<Vec<ServerInfo>>>)>,
    Extension(auth): Extension<Arc<AuthState>>,
    query: Query<RequestQueryParams>,
    req: Request<Body>,
) -> impl IntoResponse
{
    debug!("A client is connecting...");

    let uri = req.uri().to_string();
    let id = query.0.id;

    let mut uid = match current_session(&auth, &headers).await {
        Ok(Some(session)) => session.uid,
        Ok(None) => String::new(),
        Err(status) => return status.into_response(),
    };

    let (addr, id, game_server_key) = {
        let mut full_server = server.lock_with_timeout().await;
        let mut user_data: Option<UserData> = None;

        if !uid.is_empty() {
            if let Ok(ret) = full_server.ws_server.db.read_user_by_id(&uid) {
                user_data = ret;
            }
        }

        if let Some(game_server) = full_server.game_servers.get_mut(&id.to_string()) {
            let max_player_count = game_server.config.max_players as usize;

            // Guests need their ID to host a sandbox or take a 1v1 seat. In the arena they stay
            // anonymous, so that one browser can play in several tabs.
            let is_arena =
                game_server.host_uid.is_none() && game_server.config.allowed_uids.is_empty();
            if uid.is_empty() && !is_arena {
                uid = guest::id_from(&headers).unwrap_or_default();
            }

            if game_server.player_count >= max_player_count as u32 {
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .body("The lobby is filled.".into())
                    .unwrap();
            } else if !game_server.config.allowed_uids.is_empty()
                && !game_server.config.allowed_uids.contains(&uid)
            {
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .body("You are not allowed to join this server.".into())
                    .unwrap();
            }

            let game_server_key = id.to_string();

            full_server.ws_server.counter += 1;
            let id = full_server.ws_server.counter;

            let ip = client_ip(addr.ip(), &headers, PRODUCTION);

            let client = WebSocketClient::new(
                addr,
                server.clone(),
                id,
                uid.clone(),
                user_data,
                ip,
                game_server_key.clone(),
            );
            let ip = client.addr;

            full_server.ws_server.ws_clients.insert(id, client);

            (ip, full_server.ws_server.counter, game_server_key)
        } else {
            return Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .body("Invalid server ID.".into())
                .unwrap();
        }
    };

    ws.on_upgrade(move |socket| {
        wss::incoming_scoring_connection(socket, server.clone(), id, addr, game_server_key, uid)
    })
}

/// Why a player cannot host another sandbox, or `None` if they can.
fn hosting_refusal(
    game_servers: &HashMap<String, GameServer>,
    uid: &str,
    ip: &str,
) -> Option<&'static str>
{
    let hosts = |game_server: &GameServer| game_server.host_uid.as_deref() == Some(uid);
    if game_servers.values().any(hosts) {
        return Some("You are already hosting another sandbox.");
    }
    // Only sandboxes have a host ID. Invitation games share the address field.
    let same_address = |game_server: &GameServer| {
        game_server.host_uid.is_some() && game_server.host_ip.as_deref() == Some(ip)
    };
    if guest::is_guest(uid) && game_servers.values().any(same_address) {
        return Some("A guest on your network is already hosting a sandbox. Sign in to host another.");
    }
    None
}

impl Server
{
    pub async fn init(configs: HashMap<String, GameServerConfig>)
    {
        let mut ws_server = WebSocketServer::new().await;
        let mut game_servers: HashMap<String, GameServer> = HashMap::new();

        // ws_server.db.drop_database();

        let settings = std::fs::read_to_string("tokens.txt").expect("Unable to read tokens.txt.");
        let google = optional_setting(&settings, "GOOGLE_CLIENT_ID").map(|client_id| {
            let test_keys = optional_setting(&settings, "GOOGLE_KEYS_URL").filter(|_| !PRODUCTION);
            Google::new(client_id, test_keys.unwrap_or(google::KEYS_URL.to_string()))
        });
        let auth = Arc::new(AuthState {
            pool: ws_server.db.pool.clone(),
            origins: parse_origins(
                &optional_setting(&settings, "ALLOWED_ORIGINS")
                    .expect("Set ALLOWED_ORIGINS in tokens.txt."),
            ),
            secure: PRODUCTION,
            challenges: Default::default(),
            google,
        });
        let allowed_origins: Vec<HeaderValue> = auth
            .origins
            .iter()
            .map(|origin| origin.parse().expect("ALLOWED_ORIGINS has an invalid entry."))
            .collect();
        assert!(!allowed_origins.is_empty(), "ALLOWED_ORIGINS is empty.");

        let session_pool = auth.pool.clone();
        std::thread::spawn(move || loop {
            if let Err(e) = session::purge_expired(&session_pool) {
                error!("Could not delete expired sessions: {}", e);
            }
            std::thread::sleep(Duration::from_secs(60 * 60));
        });

        for (id, config) in configs.into_iter() {
            let id = id.clone();

            let wanted_shape_count = config.wanted_shape_count;
            let mut game_server = GameServer::new(config, None);
            for _ in 0..wanted_shape_count {
                game_server.spawn_random_shape();
            }

            game_servers.insert(id, game_server);
        }

        let server = Arc::new(AsyncMutex::new(Server {
            ws_server,
            game_servers,
        }));

        let settler_url = optional_setting(&settings, "SETTLER_URL");
        let settler_secret = optional_setting(&settings, "SETTLER_SECRET");
        let pots: PotsExtension = match (settler_url, settler_secret) {
            (Some(url), Some(secret)) => {
                let settler = Settler::new(url, secret);
                let pots = Pots::start(auth.pool.clone(), settler, server.clone()).await;
                Some(pots.expect("Could not recover the pot games."))
            }
            (None, None) => None,
            _ => panic!("Set both SETTLER_URL and SETTLER_SECRET in tokens.txt, or neither."),
        };

        let other_other_server_clone = server.clone();
        let other_server_clone = server.clone();
        let server_clone = server.clone();
        let servers = Arc::new(Mutex::new(Vec::<ServerInfo>::new()));

        let server_state: (Arc<AsyncMutex<Server>>, Arc<Mutex<Vec<ServerInfo>>>) =
            (server.clone(), servers.clone());

        tokio::task::spawn(async move {
            #[derive(serde::Serialize, serde::Deserialize)]
            pub struct RegistrationInfo
            {
                pub name: String,
            };

            #[derive(serde::Serialize, serde::Deserialize)]
            pub struct PlayerInfoRequest
            {
                pub identifier: String,
                pub category: String,
            };

            let app = Router::new()
                .route("/scoring", axum::routing::get(connect_scoring_client))
                .route("/1v1", axum::routing::get(connect_1v1_client))
                .route("/servers", axum::routing::get(move |State((_, servers)): State<(Arc<AsyncMutex<Server>>, Arc<Mutex<Vec<ServerInfo>>>)>| async move
                {
                    let servers = &mut *servers.lock().unwrap();

                    Response::builder()
                        .status(StatusCode::OK)
                        .header("Content-Type", "application/json")
                        .body(serde_json::to_string(&servers).unwrap())
                        .unwrap()
                }))
                .route("/create_server", axum::routing::post(move
                |
                    ConnectInfo(addr): ConnectInfo<SocketAddr>,
                    headers: HeaderMap,
                    Extension(auth): Extension<Arc<AuthState>>,
                    Query(params): Query<HashMap<String, bool>>,
                    State((_, _)): State<(Arc<AsyncMutex<Server>>, Arc<Mutex<Vec<ServerInfo>>>)>
                | async move
                {
                    let private = params.get("private").unwrap_or(&false);

                    let player = match player_or_guest(&auth, &headers).await
                    {
                        Ok(player) => player,
                        Err(status) =>
                        {
                            return Response::builder()
                                .status(status)
                                .body("Something went wrong. Please try again.".to_string())
                                .unwrap();
                        }
                    };
                    let uid = player.uid;
                    let ip = client_ip(addr.ip(), &headers, PRODUCTION);

                    let mut full_server = server.lock_with_timeout().await;

                    if let Some(refusal) = hosting_refusal(&full_server.game_servers, &uid, &ip)
                    {
                        return Response::builder()
                            .status(StatusCode::BAD_REQUEST)
                            .body(refusal.to_string())
                            .unwrap();
                    }

                    let wanted_shape_count = 50;
                    let id = randstr!(16);

                    let config = GameServerConfig
                    {
                        arena_size: 2500.0,
                        wanted_shape_count,
                        disabled_flags: vec![Inputs::SwitchTank, Inputs::GodMode],
                        game_mode: GameMode::Sandbox,
                        private: *private,
                        max_players: 50,
                        allowed_uids: Vec::new(),
                        bot_count: 0
                    };

                    let server_info = ServerInfo
                    {
                        id: id.clone(),
                        gamemode: config.game_mode.to_string(),
                        player_count: 0,
                        private: config.private,
                        host: Some(uid.clone())
                    };

                    let host_ip = guest::is_guest(&uid).then_some(ip);
                    let mut game_server = GameServer::new(config, Some(uid));
                    game_server.host_ip = host_ip;
                    for _ in 0..wanted_shape_count
                    {
                        game_server.spawn_random_shape();
                    }

                    full_server.game_servers.insert(id, game_server);

                    let mut response = Response::builder()
                        .status(StatusCode::OK)
                        .header("Content-Type", "application/json");
                    if let Some(cookie) = player.cookie
                    {
                        response = response.header(SET_COOKIE, cookie);
                    }
                    response.body(serde_json::to_string(&server_info).unwrap()).unwrap()
                }))
                .route("/get_player_info", axum::routing::post(move
                |
                    Query(params): Query<HashMap<String, String>>,
                    State((server, _)): State<(Arc<AsyncMutex<Server>>, Arc<Mutex<Vec<ServerInfo>>>)>,
                    Json(body): Json<PlayerInfoRequest>
                | async move
                {
                    match body.category.as_str()
                    {
                        "uid" =>
                        {
                            let mut full_server = server.lock_with_timeout().await;
                            let user = full_server.ws_server.db.read_user_by_id(&body.identifier).unwrap();

                            if let Some(user) = user
                            {
                                return Response::builder()
                                    .status(StatusCode::OK)
                                    .header("Content-Type", "application/json")
                                    .body(serde_json::to_string(&user).unwrap())
                                    .unwrap()
                            }
                        },
                        "name" =>
                        {
                            let mut full_server = server.lock_with_timeout().await;
                            let user = full_server.ws_server.db.read_user_by_name(&body.identifier).unwrap();

                            if let Some(user) = user
                            {
                                return Response::builder()
                                    .status(StatusCode::OK)
                                    .header("Content-Type", "application/json")
                                    .body(serde_json::to_string(&user).unwrap())
                                    .unwrap()
                            }
                        },
                        _ => ()
                    }

                    Response::builder()
                        .status(StatusCode::BAD_REQUEST)
                        .body("Invalid UID.".to_string())
                        .unwrap()
                }))
                .route("/register", axum::routing::post(move
                |
                    headers: HeaderMap,
                    Extension(auth): Extension<Arc<AuthState>>,
                    Json(body): Json<RegistrationInfo>
                | async move
                {
                    let name = body.name.trim().to_string();
                    if name.is_empty() || name.len() > 18
                    {
                        return Response::builder()
                            .status(StatusCode::BAD_REQUEST)
                            .body("Names must be 1 to 18 characters long.".to_string())
                            .unwrap();
                    }

                    let uid = match require_session(&auth, &headers).await
                    {
                        Ok(uid) => uid,
                        Err((status, message)) =>
                        {
                            return Response::builder()
                                .status(status)
                                .body(message.to_string())
                                .unwrap();
                        }
                    };

                    let registered = auth::blocking(&auth, move |pool|
                    {
                        DatabaseContext::register_name(pool, &uid, &name)
                    }).await;

                    Response::builder()
                        .status(match registered
                        {
                            Ok(true) => StatusCode::OK,
                            Ok(false) => StatusCode::CONFLICT,
                            Err(status) => status,
                        })
                        .body("".to_string())
                        .unwrap()
                }))
                .route("/leaderboard", axum::routing::get(move
                |
                    State((server, _)): State<(Arc<AsyncMutex<Server>>, Arc<Mutex<Vec<ServerInfo>>>)>
                | async move
                {
                    let full_server = server.lock().await;

                    Response::builder()
                        .status(StatusCode::OK)
                        .body(serde_json::to_string(&full_server.ws_server.db.leaderboard).unwrap())
                        .unwrap()
                }))              
                .merge(auth::routes::router())
                .merge(invites::routes::router())
                .merge(pots::routes::router())
                .layer(Extension(invites::routes::Invites::default()))
                .layer(Extension(pots))
                .layer(Extension(server_state.0.clone()))
                .layer(axum::middleware::from_fn(require_origin))
                .layer(Extension(auth))
                .layer(
                    tower_http::cors::CorsLayer::new()
                        .allow_origin(allowed_origins)
                        .allow_methods([Method::GET, Method::POST])
                        .allow_headers([CONTENT_TYPE])
                        .allow_credentials(true),
                )
                .with_state(server_state);

            let listener =
                tokio::net::TcpListener::bind(format!("0.0.0.0:{}", utils::config::PORT))
                    .await
                    .unwrap();

            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });

        std::thread::spawn(move || {
            let refresh_top_players = || {
                let users = {
                    let full_server = other_server_clone.blocking_lock();
                    full_server.ws_server.db.read_all_users()
                };

                let mut top_players: [[LeaderboardEntry; 10]; TankCategories::COUNT - 1 + 1] =
                    Default::default();

                if let Ok(users) = users {
                    for category_index in 0..(TankCategories::COUNT - 1) {
                        let mut category_users: Vec<_> = users
                            .iter()
                            .map(|user| LeaderboardEntry {
                                name: user.name.clone(),
                                elo: user.elo[category_index].rating,
                            })
                            .collect();

                        category_users.sort_by(|a, b| {
                            b.elo
                                .partial_cmp(&a.elo)
                                .unwrap_or(std::cmp::Ordering::Equal)
                        });

                        for (i, entry) in category_users.iter().take(10).enumerate() {
                            top_players[category_index][i] = entry.clone();
                        }
                    }

                    let mut category_users: Vec<_> = users
                        .iter()
                        .map(|user| LeaderboardEntry {
                            name: user.name.clone(),
                            elo: user.elo.iter().map(|x| x.rating).sum::<f64>()
                                / user.elo.len() as f64,
                        })
                        .collect();

                    category_users.sort_by(|a, b| {
                        b.elo
                            .partial_cmp(&a.elo)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });

                    for (i, entry) in category_users.iter().take(10).enumerate() {
                        top_players[TankCategories::COUNT - 1][i] = entry.clone();
                    }
                } else {
                    error!("An error occured when fetching stuff:", users.unwrap_err());
                }

                {
                    let mut full_server = other_server_clone.blocking_lock();
                    full_server.ws_server.db.leaderboard = top_players;
                }
            };

            refresh_top_players();

            let mut interval = std::time::Duration::from_mins(5);
            loop {
                std::thread::sleep(interval);
                refresh_top_players();
            }
        });


        std::thread::spawn(move || {
            let mut interval = std::time::Duration::from_secs(20);
            loop {
                std::thread::sleep(interval);

                {
                    let mut full_server = other_other_server_clone.blocking_lock();
                    let _ = full_server.ws_server.db.ping();
                }
            }
        });

        let mut interval = tokio::time::interval(tokio::time::Duration::from_millis(config::MSPT));
        loop {
            interval.tick().await;

            {
                let mut full_server = &mut *server_clone.lock_with_timeout().await;

                let instant = Instant::now();
                {
                    let mut servers = &mut *servers.lock().unwrap();
                    servers.clear();

                    let deletions: Vec<String> = full_server
                        .game_servers
                        .iter_mut()
                        .filter(|(id, game_server)| {
                            ((game_server.config.game_mode != GameMode::FFA)
                                // Pot games stay until they have a result.
                                && game_server.pot.is_none()
                                && (game_server
                                    .last_tick
                                    .duration_since(game_server.creation_tick))
                                    >= Duration::from_secs_f32(30.0)
                                && game_server
                                    .entities
                                    .iter()
                                    .filter(|(id, entity)| {
                                        matches!(&*(**entity).borrow(), GenericEntity::Tank(_))
                                    })
                                    .count()
                                    == 0)
                                || game_server.arena_state == ArenaState::Closed
                        })
                        .map(|(id, _)| id.clone())
                        .collect();

                    for id in deletions.into_iter() {
                        full_server.game_servers.remove(&id);
                    }

                    for (id, game_server) in full_server.game_servers.iter_mut() {
                        let player_count = game_server.player_count;

                        if !game_server.config.private {
                            servers.push(ServerInfo {
                                id: if game_server.config.private {
                                    String::new()
                                } else {
                                    id.clone()
                                },
                                gamemode: game_server.config.game_mode.to_string(),
                                player_count,
                                private: game_server.config.private,
                                host: game_server.host_uid.clone(),
                            });
                        }

                        game_server.tick(&mut full_server.ws_server);
                    }
                }


                {
                    full_server
                        .ws_server
                        .tick(&mut full_server.game_servers)
                        .await;
                }
            }
        }
    }
}

#[cfg(test)]
pub mod tests
{
    use super::*;
    use crate::connection::apis::tests::test_pool;

    /// A WebSocket server without clients, connected to the test database.
    pub fn test_ws_server() -> WebSocketServer
    {
        WebSocketServer {
            ws_clients: HashMap::new(),
            counter: 0,
            ticks: 0,
            db: DatabaseContext {
                pool: test_pool(),
                leaderboard: Default::default(),
            },
            ranked_clients: Default::default(),
            ranked_requests: HashMap::new(),
        }
    }

    fn sandbox(host: &str, host_ip: Option<&str>) -> GameServer
    {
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
        let mut game_server = GameServer::new(config, Some(host.to_string()));
        game_server.host_ip = host_ip.map(str::to_string);
        game_server
    }

    /// A player with six basic tanks.
    pub fn test_player(uid: &str) -> RankedRequest
    {
        let tank = TankInfo::parse(EntityIdentityIds::BasicTank as u8, &[0; 9]).unwrap();
        let user_data = UserData {
            id: uid.to_string(),
            name: uid.to_string(),
            elo: [Glicko2Rating::default(); TankCategories::COUNT - 1],
        };
        RankedRequest::new([tank; 6], user_data)
    }

    #[test]
    fn illegal_tanks_and_builds_are_refused()
    {
        let basic = EntityIdentityIds::BasicTank as u8;
        assert!(TankInfo::parse(basic, &[7, 7, 7, 7, 5, 0, 0, 0, 0]).is_some());
        assert!(TankInfo::parse(basic, &[7, 7, 7, 7, 6, 0, 0, 0, 0]).is_none(), "34 points");
        assert!(TankInfo::parse(basic, &[255; 9]).is_none());
        assert!(TankInfo::parse(basic, &[0; 8]).is_none());
        assert!(TankInfo::parse(EntityIdentityIds::Square as u8, &[0; 9]).is_none());
        assert!(TankInfo::parse(255, &[0; 9]).is_none());
        assert_eq!(test_player("a").elo(), 1500.0);
    }

    #[test]
    fn players_host_one_sandbox_and_guests_one_per_address()
    {
        let game_servers = HashMap::from([
            ("a".to_string(), sandbox("guest:1", Some("192.0.2.1"))),
            ("b".to_string(), sandbox("account", None)),
        ]);
        let allowed = |uid, ip| hosting_refusal(&game_servers, uid, ip).is_none();

        assert!(!allowed("guest:1", "192.0.2.9"));
        assert!(!allowed("guest:2", "192.0.2.1"));
        assert!(allowed("guest:2", "192.0.2.2"));
        assert!(!allowed("account", "192.0.2.2"));
        assert!(allowed("other account", "192.0.2.1"));
    }

    #[test]
    fn invitation_games_do_not_stop_guests_from_hosting()
    {
        let mut game_server = match_server([test_player("guest:1"), test_player("guest:2")], false);
        game_server.host_ip = Some("192.0.2.1".to_string());
        let game_servers = HashMap::from([("a".to_string(), game_server)]);

        assert_eq!(hosting_refusal(&game_servers, "guest:3", "192.0.2.1"), None);
    }
}
