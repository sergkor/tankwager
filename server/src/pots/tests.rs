use axum::{
    body::{
        to_bytes,
        Body,
    },
    extract::{
        ConnectInfo,
        Path,
        State,
    },
    http::Request,
    routing::{
        get,
        post,
    },
    Extension,
    Json,
    Router,
};
use hyper::{
    HeaderMap,
    StatusCode,
};
use serde_json::{
    json,
    Value,
};
use std::net::SocketAddr;
use tokio::sync::mpsc::error::TryRecvError;
use tower::ServiceExt;

use super::{
    store::{
        HoldOutcome,
        Seat,
        HOLD,
    },
    *,
};
use crate::{
    auth::{
        account::{
            self,
            Login,
        },
        random_hex,
        session,
        AuthState,
    },
    connection::apis::{
        tests::test_pool,
        DatabaseContext,
    },
    game::entity::components::entity_identity::EntityIdentityIds,
    server::tests::{
        test_player,
        test_ws_server,
    },
};

const SECRET: &str = "a secret";

/// Stands in for the signing service and the chain.
#[derive(Default)]
struct Chain
{
    matches: HashMap<String, Value>,
    /// Every result the service was asked for.
    results: Vec<(String, Value)>,
    /// What `/result` answers instead of settling at once.
    answer: Option<(u16, Value)>,
    is_down: bool,
}

type SharedChain = Arc<Mutex<Chain>>;
type Answer = (StatusCode, Json<Value>);

fn answer(chain: &SharedChain, headers: &HeaderMap, body: impl FnOnce(&mut Chain) -> Answer) -> Answer
{
    assert_eq!(headers["authorization"], format!("Bearer {SECRET}"));
    let mut chain = chain.lock().unwrap();
    if chain.is_down {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": "down" })));
    }
    body(&mut chain)
}

fn ok(body: Value) -> Answer
{
    (StatusCode::OK, Json(body))
}

async fn serve_chain() -> (SharedChain, String)
{
    let chain = SharedChain::default();
    let app = Router::new()
        .route("/status", get(|State(chain): State<SharedChain>, headers: HeaderMap| async move {
            answer(&chain, &headers, |_| ok(json!({
                "chain_id": 31337, "escrow": "0xe", "usdc": "0xc", "min_deposit": "1000000",
                "max_deposit": "100000000", "paused": false,
            })))
        }))
        .route("/ticket", post(
            |State(chain): State<SharedChain>, headers: HeaderMap, Json(ticket): Json<Value>| async move {
                answer(&chain, &headers, |_| ok(json!({
                    "expires_at": unix_now() + 300,
                    "signature": format!("{} {} {}", ticket["player"], ticket["seat"], ticket["elo"]),
                })))
            },
        ))
        .route("/match/:id", get(
            |State(chain): State<SharedChain>, headers: HeaderMap, Path(id): Path<String>| async move {
                answer(&chain, &headers, |chain| {
                    ok(chain.matches.get(&id).cloned().unwrap_or(on_chain("none", 0, None, 0)))
                })
            },
        ))
        .route("/result", post(
            |State(chain): State<SharedChain>, headers: HeaderMap, Json(result): Json<Value>| async move {
                answer(&chain, &headers, |chain| {
                    let id = result["id"].as_str().unwrap().to_string();
                    chain.results.push((id, result["winner"].clone()));
                    if let Some((status, body)) = &chain.answer {
                        return (StatusCode::from_u16(*status).unwrap(), Json(body.clone()));
                    }
                    ok(json!({ "state": "settled", "signature": "0xs", "transaction": "0xt" }))
                })
            },
        ))
        .with_state(chain.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (chain, url)
}

fn on_chain(status: &str, host: u64, opponent: Option<&str>, deposit: u64) -> Value
{
    json!({
        "status": status, "host_deposit": host.to_string(), "host_risk": (host / 2).to_string(),
        "opponent": opponent, "opponent_deposit": deposit.to_string(),
        "opponent_risk": (deposit / 2).to_string(),
        "refundable_at": if opponent.is_some() { unix_now() + 3600 } else { 0 },
    })
}

struct App
{
    router: Router,
    pots: Arc<Pots>,
    results: UnboundedReceiver<PotResult>,
    chain: SharedChain,
}

struct Account
{
    uid: String,
    wallet: String,
    name: String,
    cookie: String,
}

async fn app_with(pool: Pool) -> App
{
    let (chain, url) = serve_chain().await;
    let server = Arc::new(AsyncMutex::new(Server {
        ws_server: test_ws_server(),
        game_servers: HashMap::new(),
    }));
    let settler = Settler::new(url, SECRET.to_string());
    let (pots, results) = Pots::new(pool.clone(), settler, server);
    let router = routes::router()
        .layer(Extension(auth(pool)))
        .layer(Extension(Some(pots.clone())));
    App { router, pots, results, chain }
}

async fn app() -> App
{
    app_with(test_pool()).await
}

fn auth(pool: Pool) -> Arc<AuthState>
{
    Arc::new(AuthState {
        pool,
        origins: Vec::new(),
        secure: false,
        challenges: Default::default(),
        google: None,
    })
}

fn account(pool: &Pool) -> Account
{
    let wallet = format!("0x{}", random_hex::<20>());
    let uid = account::log_in(pool, &Login::Wallet(wallet.clone())).unwrap();
    let name = random_hex::<6>();
    assert!(DatabaseContext::register_name(pool, &uid, &name).unwrap());
    let cookie = format!("session={}", session::create_session(pool, &uid, 60).unwrap());
    Account { uid, wallet, name, cookie }
}

fn tanks(identity: EntityIdentityIds) -> Value
{
    let tank = json!({ "identity": identity as u8, "build": [0, 0, 0, 0, 0, 0, 0, 0, 0] });
    json!({ "tanks": vec![tank; 6], "listed": true })
}

async fn send_from(
    router: &Router,
    address: [u8; 4],
    method: &str,
    path: &str,
    cookie: &str,
    body: Value,
) -> (u16, Value)
{
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("cookie", cookie)
        .header("content-type", "application/json")
        .extension(ConnectInfo(SocketAddr::from((address, 1000))))
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 65_536).await.unwrap();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, body)
}

impl App
{
    async fn send(&self, method: &str, path: &str, cookie: &str, body: Value) -> (u16, Value)
    {
        // An address of its own for every request, so that only one test meets the limit.
        let address = std::array::from_fn(|_| rand::random());
        send_from(&self.router, address, method, path, cookie, body).await
    }

    async fn show(&self, id: &str, cookie: &str) -> (u16, Value)
    {
        self.send("GET", &format!("/pots/{id}"), cookie, json!({})).await
    }

    async fn join(&self, id: &str, player: &Account) -> (u16, Value)
    {
        let body = tanks(EntityIdentityIds::Twin);
        self.send("POST", &format!("/pots/{id}/join"), &player.cookie, body).await
    }

    fn set(&self, id: &str, state: Value)
    {
        self.chain.lock().unwrap().matches.insert(id.to_string(), state);
    }

    /// Creates a match, deposits for the host and waits like their browser.
    async fn open(&self, host: &Account) -> (String, UnboundedReceiver<String>)
    {
        let body = tanks(EntityIdentityIds::BasicTank);
        let (status, ticket) = self.send("POST", "/pots", &host.cookie, body).await;
        assert_eq!(status, 200, "{ticket}");
        let id = ticket["id"].as_str().unwrap().to_string();
        self.set(&id, on_chain("open", 10_000_000, None, 0));
        self.pots.check_watched().await;
        let games = self.pots.wait(&id);
        (id, games)
    }

    /// Like `open`, and then deposits for the opponent.
    async fn play(&self, host: &Account, opponent: &Account) -> String
    {
        let (id, _games) = self.open(host).await;
        assert_eq!(self.join(&id, opponent).await.0, 200);
        self.set(&id, on_chain("active", 10_000_000, Some(&opponent.wallet), 4_000_000));
        self.pots.check_watched().await;
        assert_eq!(self.status(&id), "playing");
        id
    }

    fn status(&self, id: &str) -> String
    {
        store::find(&self.pots.pool, id, 0).unwrap().unwrap().status
    }
}

#[tokio::test]
#[ignore = "needs the local MySQL container"]
async fn two_wallets_play_and_the_result_is_settled()
{
    let mut app = app().await;
    let (host, opponent) = (account(&app.pots.pool), account(&app.pots.pool));
    let stranger = account(&app.pots.pool);

    let (status, ticket) =
        app.send("POST", "/pots", &host.cookie, tanks(EntityIdentityIds::BasicTank)).await;
    assert_eq!((status, &ticket["elo"]), (200, &json!(1500)));
    assert_eq!(ticket["signature"], json!(format!("\"{}\" 1 1500", host.wallet)));
    let id = ticket["id"].as_str().unwrap().to_string();

    // Without a deposit, only the host knows about it.
    app.pots.check_watched().await;
    assert_eq!(app.show(&id, &host.cookie).await.1["status"], json!("new"));
    assert_eq!(app.show(&id, &opponent.cookie).await.0, 404);
    assert_eq!(app.join(&id, &opponent).await.0, 404);

    app.set(&id, on_chain("open", 10_000_000, None, 0));
    app.pots.check_watched().await;
    let (_, view) = app.show(&id, "").await;
    assert_eq!((&view["status"], &view["host_deposit"]), (&json!("open"), &json!("10000000")));
    assert_eq!((&view["host_name"], &view["seat"]), (&json!(host.name), &json!(null)));

    // Nobody is asked to pay while the host is away.
    let is_listed = |list: &Value| list.as_array().unwrap().iter().any(|game| game["id"] == json!(id));
    assert!(!is_listed(&app.send("GET", "/pots", "", json!({})).await.1));
    assert_eq!(app.join(&id, &opponent).await.0, 409);
    let mut games = app.pots.wait(&id);
    assert!(is_listed(&app.send("GET", "/pots", "", json!({})).await.1));

    assert_eq!(app.join(&id, &host).await.0, 409);
    let (status, ticket) = app.join(&id, &opponent).await;
    assert_eq!(status, 200);
    assert_eq!(ticket["signature"], json!(format!("\"{}\" 2 1500", opponent.wallet)));
    assert!(!is_listed(&app.send("GET", "/pots", "", json!({})).await.1));
    assert_eq!(app.join(&id, &stranger).await.0, 409);
    assert_eq!(app.show(&id, &stranger.cookie).await.1["seat_taken"], json!(true));
    let (_, view) = app.show(&id, &opponent.cookie).await;
    assert_eq!((&view["seat_taken"], &view["holding"]), (&json!(false), &json!(true)));
    let (_, config) = app.send("GET", "/pots/config", &host.cookie, json!({})).await;
    assert_eq!(config["wallet"], json!(host.wallet));

    app.set(&id, on_chain("active", 10_000_000, Some(&opponent.wallet), 4_000_000));
    app.pots.check_watched().await;
    let game_id = games.try_recv().unwrap();
    for (player, seat) in [(&host, "host"), (&opponent, "opponent")] {
        let (_, view) = app.show(&id, &player.cookie).await;
        assert_eq!((&view["game_id"], &view["seat"]), (&json!(game_id), &json!(seat)));
        assert_eq!(app.send("GET", "/pots/mine", &player.cookie, json!({})).await.1[0]["id"], json!(id));
    }
    let (_, view) = app.show(&id, &stranger.cookie).await;
    assert_eq!((&view["game_id"], &view["status"]), (&json!(null), &json!("playing")));
    assert_eq!((&view["host_risk"], &view["opponent_risk"]), (&json!("5000000"), &json!("2000000")));
    {
        let server = app.pots.server.lock().await;
        let game = &server.game_servers[&game_id];
        assert!(game.rated && game.config.private && game.host_ip.is_none());
        assert_eq!(game.pot.as_ref().unwrap().players, [host.uid.clone(), opponent.uid.clone()]);
    }
    // One game at a time.
    let body = tanks(EntityIdentityIds::BasicTank);
    assert_eq!(app.send("POST", "/pots", &host.cookie, body).await.0, 409);

    // Looking again does not start another game.
    app.pots.watch(&id, 0);
    app.pots.check_watched().await;
    assert_eq!(app.pots.server.lock().await.game_servers.len(), 1);
    assert!(app.results.try_recv().is_err());

    app.pots.clone().finish(id.clone(), Winner::Opponent).await;
    let (_, view) = app.show(&id, &opponent.cookie).await;
    assert_eq!((&view["status"], &view["result"]), (&json!("settled"), &json!("opponent")));
    assert_eq!((&view["winner"], &view["signature"]), (&json!(opponent.wallet), &json!("0xs")));
    assert_eq!((&view["game_id"], &view["transaction"]), (&json!(null), &json!("0xt")));
    assert_eq!(app.show(&id, "").await.1["signature"], json!(null));
    assert_eq!(app.chain.lock().unwrap().results, [(id, json!(opponent.wallet))]);
}

#[tokio::test]
#[ignore = "needs the local MySQL container"]
async fn a_deposit_with_a_returned_ticket_still_counts()
{
    let app = app().await;
    let [host, first, second] = std::array::from_fn(|_| account(&app.pots.pool));
    let (id, mut games) = app.open(&host).await;
    assert_eq!(app.join(&id, &first).await.0, 200);
    let release = format!("/pots/{id}/release");
    assert_eq!(app.send("POST", &release, &first.cookie, json!({})).await.0, 204);
    assert_eq!(app.join(&id, &second).await.0, 200);

    app.set(&id, on_chain("active", 10_000_000, Some(&first.wallet), 4_000_000));
    app.pots.check_watched().await;
    let server = app.pots.server.lock().await;
    let game = &server.game_servers[&games.try_recv().unwrap()];
    assert_eq!(game.pot.as_ref().unwrap().players, [host.uid, first.uid]);
}

#[tokio::test]
#[ignore = "needs the local MySQL container"]
async fn a_match_that_cannot_be_played_is_a_draw()
{
    let mut app = app().await;
    let (host, opponent) = (account(&app.pots.pool), account(&app.pots.pool));

    // Too little time is left before the players can take a refund.
    let (id, _games) = app.open(&host).await;
    assert_eq!(app.join(&id, &opponent).await.0, 200);
    let mut late = on_chain("active", 10_000_000, Some(&opponent.wallet), 4_000_000);
    late["refundable_at"] = json!(unix_now() + TIME_TO_PLAY - 10);
    app.set(&id, late);
    app.pots.check_watched().await;
    let result = PotResult { match_id: id.clone(), winner: Winner::Draw };
    assert_eq!(app.results.try_recv(), Ok(result));
    app.pots.clone().finish(id.clone(), Winner::Draw).await;
    assert_eq!(app.chain.lock().unwrap().results, [(id, json!(null))]);

    // The server never gave this wallet a ticket.
    let (id, _games) = app.open(&host).await;
    app.set(&id, on_chain("active", 10_000_000, Some("0xother"), 4_000_000));
    app.pots.watch(&id, 0);
    app.pots.check_watched().await;
    assert_eq!(app.results.try_recv(), Ok(PotResult { match_id: id, winner: Winner::Draw }));
    assert!(app.pots.server.lock().await.game_servers.is_empty());
}

#[tokio::test]
#[ignore = "needs the local MySQL container"]
async fn cancelling_on_the_chain_closes_the_game()
{
    let app = app().await;
    let (host, opponent) = (account(&app.pots.pool), account(&app.pots.pool));
    let (id, mut games) = app.open(&host).await;
    let body = tanks(EntityIdentityIds::BasicTank);
    assert_eq!(app.send("POST", "/pots", &host.cookie, body).await.0, 409);

    app.set(&id, on_chain("cancelled", 10_000_000, None, 0));
    let check = format!("/pots/{id}/check");
    assert_eq!(app.send("POST", &check, &opponent.cookie, json!({})).await.0, 404);
    assert_eq!(app.send("POST", &check, &host.cookie, json!({})).await.0, 204);
    app.pots.check_watched().await;
    assert_eq!(app.status(&id), "cancelled");
    assert_eq!(games.try_recv(), Err(TryRecvError::Disconnected));

    // A cancellation that nobody reported is found before the opponent pays.
    let (id, _games) = app.open(&host).await;
    app.set(&id, on_chain("cancelled", 10_000_000, None, 0));
    assert_eq!(app.join(&id, &opponent).await.0, 409);
    app.pots.check_watched().await;
    assert_eq!(app.status(&id), "cancelled");
}

#[tokio::test]
#[ignore = "needs the local MySQL container"]
async fn an_outage_refuses_tickets_and_keeps_watching()
{
    let app = app().await;
    let (host, opponent) = (account(&app.pots.pool), account(&app.pots.pool));
    let (id, _games) = app.open(&host).await;
    app.pots.watch(&id, 0);
    app.chain.lock().unwrap().is_down = true;
    app.set(&id, on_chain("cancelled", 10_000_000, None, 0));
    app.pots.check_watched().await;
    assert_eq!(app.status(&id), "open");
    assert_eq!(app.join(&id, &opponent).await.0, 503);

    // The seat was not held for a ticket that never came.
    *app.pots.escrow.lock().await = None;
    let body = tanks(EntityIdentityIds::BasicTank);
    assert_eq!(app.send("POST", "/pots", &opponent.cookie, body).await.0, 503);
    let (_, config) = app.send("GET", "/pots/config", "", json!({})).await;
    assert_eq!(config, json!({ "enabled": true, "escrow": null, "wallet": null }));

    app.chain.lock().unwrap().is_down = false;
    app.pots.check_watched().await;
    assert_eq!(app.status(&id), "cancelled");
    assert!(!app.pots.watched.lock().unwrap().contains_key(&id));
}

#[tokio::test]
#[ignore = "needs the local MySQL container"]
async fn results_are_kept_and_retried()
{
    let app = app().await;
    let (host, opponent) = (account(&app.pots.pool), account(&app.pots.pool));
    let id = app.play(&host, &opponent).await;
    let pool = &app.pots.pool;

    // Nothing is signed before there is a result, and the first result stays.
    app.pots.try_settle(&id).await.unwrap();
    assert!(app.chain.lock().unwrap().results.is_empty());
    assert!(store::finish(pool, &id, Winner::Host).unwrap());
    assert!(!store::finish(pool, &id, Winner::Draw).unwrap());

    app.chain.lock().unwrap().is_down = true;
    assert!(app.pots.try_settle(&id).await.is_err());
    app.chain.lock().unwrap().is_down = false;

    // An empty gas wallet: the winner can already submit the signature.
    let signed = json!({ "state": "signed", "signature": "0xs", "transaction": null });
    app.chain.lock().unwrap().answer = Some((200, signed));
    assert!(app.pots.try_settle(&id).await.unwrap_err().contains("gas wallet"));
    let (_, view) = app.show(&id, &host.cookie).await;
    assert_eq!((&view["status"], &view["signature"]), (&json!("finished"), &json!("0xs")));

    app.chain.lock().unwrap().answer = None;
    app.pots.try_settle(&id).await.unwrap();
    assert_eq!(app.status(&id), "settled");
    app.pots.try_settle(&id).await.unwrap();
    let results = app.chain.lock().unwrap().results.clone();
    assert_eq!(results, vec![(id, json!(host.wallet)); 2]);
}

#[tokio::test]
#[ignore = "needs the local MySQL container"]
async fn a_refused_result_follows_the_chain()
{
    let app = app().await;
    let (host, opponent) = (account(&app.pots.pool), account(&app.pots.pool));
    let id = app.play(&host, &opponent).await;
    assert!(store::finish(&app.pots.pool, &id, Winner::Host).unwrap());
    app.chain.lock().unwrap().answer = Some((409, json!({ "error": "The match is cancelled." })));

    // Not confirmed yet.
    assert!(app.pots.try_settle(&id).await.is_err());
    assert_eq!(app.status(&id), "finished");
    app.set(&id, on_chain("cancelled", 10_000_000, Some(&opponent.wallet), 4_000_000));
    app.pots.try_settle(&id).await.unwrap();
    assert_eq!(app.status(&id), "cancelled");
}

#[tokio::test]
#[ignore = "needs the local MySQL container"]
async fn a_restart_makes_running_games_draws()
{
    // Recovery changes every match, so it needs a database of its own.
    let mut conn = test_pool().get_conn().unwrap();
    let name = format!("tankwager_test_{}", random_hex::<4>());
    mysql::prelude::Queryable::query_drop(&mut conn, format!("CREATE DATABASE {name}")).unwrap();
    let url = format!("mysql://root:localdev@127.0.0.1:3306/{name}?pool_min=1");
    let pool = DatabaseContext::from_url(&url).pool;

    let app = app_with(pool.clone()).await;
    let players: [_; 4] = std::array::from_fn(|_| account(&pool));
    let running = app.play(&players[0], &players[1]).await;
    let (joined, _games) = app.open(&players[2]).await;
    assert_eq!(app.join(&joined, &players[3]).await.0, 200);

    let restarted = app_with(pool.clone()).await;
    // The deposit arrived while the server was down.
    let active = on_chain("active", 10_000_000, Some(&players[3].wallet), 4_000_000);
    restarted.set(&joined, active);
    restarted.pots.recover().await.unwrap();
    for _ in 0..100 {
        if restarted.status(&running) == "settled" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(restarted.chain.lock().unwrap().results, [(running, json!(null))]);

    restarted.pots.check_watched().await;
    assert_eq!(restarted.status(&joined), "playing");
    assert_eq!(restarted.pots.server.lock().await.game_servers.len(), 1);
    mysql::prelude::Queryable::query_drop(&mut conn, format!("DROP DATABASE {name}")).unwrap();
}

fn seat(player: &Account, elo: u16) -> Seat
{
    let tanks = test_player("a").tanks;
    Seat { wallet: player.wallet.clone(), elo, tanks, ip: random_hex::<8>() }
}

#[test]
#[ignore = "needs the local MySQL container"]
fn only_one_player_can_hold_the_seat()
{
    let pool = test_pool();
    let host = account(&pool);
    let players: Vec<_> = (0..6).map(|_| account(&pool)).collect();
    let id = format!("0x{}", random_hex::<32>());
    let now = unix_now();
    assert!(store::create(&pool, &id, &seat(&host, 1500), true, now).unwrap());
    assert_eq!(store::hold(&pool, &id, &seat(&players[0], 1500), now).unwrap(), HoldOutcome::NotOpen);
    assert!(store::opened(&pool, &id, 1_000_000).unwrap());
    assert_eq!(store::hold(&pool, &id, &seat(&host, 1500), now).unwrap(), HoldOutcome::OwnMatch);

    let outcomes: Vec<_> = std::thread::scope(|scope| {
        let (pool, id) = (&pool, &id);
        let hold = |player| scope.spawn(move || store::hold(pool, id, &seat(player, 1500), now).unwrap());
        let running: Vec<_> = players.iter().map(hold).collect();
        running.into_iter().map(|running| running.join().unwrap()).collect()
    });
    let held = |outcome: &&HoldOutcome| **outcome == HoldOutcome::Held(1500);
    assert_eq!(outcomes.iter().filter(held).count(), 1);
    assert_eq!(outcomes.iter().filter(|outcome| **outcome == HoldOutcome::Taken).count(), 5);

    // The seat is free again after the hold.
    let later = now + HOLD;
    let winner = outcomes.iter().position(|outcome| *outcome == HoldOutcome::Held(1500)).unwrap();
    let next = &players[(winner + 1) % players.len()];
    assert_eq!(store::hold(&pool, &id, &seat(next, 1600), later).unwrap(), HoldOutcome::Held(1600));
    // A new ticket cannot change the ELO, and there are only three.
    assert_eq!(store::hold(&pool, &id, &seat(next, 1000), later).unwrap(), HoldOutcome::Held(1600));
    assert_eq!(store::hold(&pool, &id, &seat(next, 1000), later).unwrap(), HoldOutcome::Held(1600));
    assert_eq!(store::hold(&pool, &id, &seat(next, 1000), later).unwrap(), HoldOutcome::TooMany);
}

#[tokio::test]
#[ignore = "needs the local MySQL container"]
async fn pots_need_a_session_a_wallet_and_a_name()
{
    let app = app().await;
    let pool = app.pots.pool.clone();
    let session = |login| {
        let uid = account::log_in(&pool, &login).unwrap();
        (format!("session={}", session::create_session(&pool, &uid, 60).unwrap()), uid)
    };
    let (google, google_uid) = session(Login::Google(random_hex::<10>()));
    assert!(DatabaseContext::register_name(&pool, &google_uid, &random_hex::<6>()).unwrap());
    let (nameless, _) = session(Login::Wallet(format!("0x{}", random_hex::<20>())));

    let body = || tanks(EntityIdentityIds::BasicTank);
    assert_eq!(app.send("POST", "/pots", "", body()).await.0, 401);
    let (status, message) = app.send("POST", "/pots", &google, body()).await;
    assert_eq!((status, message), (403, json!("Link a wallet to play for USDC.")));
    let (status, message) = app.send("POST", "/pots", &nameless, body()).await;
    assert_eq!((status, message), (403, json!("Choose a name before you play for USDC.")));

    // A wallet has a few tries, then has to wait until its tickets expire.
    let host = account(&pool);
    for _ in 0..4 {
        assert_eq!(app.send("POST", "/pots", &host.cookie, body()).await.0, 200);
    }
    assert_eq!(app.send("POST", "/pots", &host.cookie, body()).await.0, 429);
    // So does an address, whatever the wallet.
    let address = [203, 0, 113, rand::random()];
    for i in 0..=10 {
        let player = account(&pool);
        let (status, _) =
            send_from(&app.router, address, "POST", "/pots", &player.cookie, body()).await;
        assert_eq!(status, if i < 10 { 200 } else { 429 });
    }
}

#[tokio::test]
#[ignore = "needs the local MySQL container"]
async fn servers_without_a_signing_service_have_no_pots()
{
    let router = routes::router()
        .layer(Extension(auth(test_pool())))
        .layer(Extension(None::<Arc<Pots>>));
    let get = |path| send_from(&router, [192, 0, 2, 1], "GET", path, "", json!({}));
    assert_eq!(get("/pots/config").await, (200, json!({ "enabled": false, "escrow": null, "wallet": null })));
    assert_eq!(get("/pots").await.0, 404);
    assert_eq!(get("/pots/0x1").await.0, 404);
}
