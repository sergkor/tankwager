use axum::{
    extract::{
        ConnectInfo,
        Extension,
        Path,
        Query,
        WebSocketUpgrade,
    },
    response::Response,
    routing::{
        get,
        post,
    },
    Json,
    Router,
};
use hyper::{
    HeaderMap,
    StatusCode,
};
use std::{
    net::SocketAddr,
    sync::Arc,
};

use super::{
    settler::{
        ChainStatus,
        EscrowStatus,
        Ticket,
        HOST_SEAT,
        OPPONENT_SEAT,
    },
    store::{
        self,
        HoldOutcome,
        Record,
        Seat,
        HOLD,
    },
    unix_now,
    Pots,
};
use crate::{
    auth::{
        blocking,
        current_session,
        random_hex,
        request::client_ip,
        require_session,
        AuthState,
    },
    error,
    game::pot::Winner,
    invites::routes::{
        hold,
        take_seat,
        Refusal,
        SeatRequest,
        FAILED,
    },
    utils::config::PRODUCTION,
};

/// `None` when no signing service is configured.
pub type PotsExtension = Option<Arc<Pots>>;

const NOT_FOUND: Refusal = (StatusCode::NOT_FOUND, "This game was not found.");
const UNAVAILABLE: Refusal = (
    StatusCode::SERVICE_UNAVAILABLE,
    "Games for USDC are unavailable right now. You can still play free games.",
);
const MAX_SHOWN: usize = 50;
/// How long the chain is followed after a player says that something changed.
const CHECK_TIME: u64 = 60;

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
struct ConfigResponse
{
    /// Whether this server has pots at all.
    enabled: bool,
    /// `None` while the chain cannot be reached.
    escrow: Option<EscrowStatus>,
    /// The player's own linked wallet, so that the client can check the selected one.
    wallet: Option<String>,
}

/// A ticket and everything the wallet needs to use it.
#[derive(serde::Serialize)]
struct TicketResponse
{
    id: String,
    elo: u16,
    #[serde(flatten)]
    ticket: Ticket,
}

/// What a player may know about a match. Amounts are strings, as in the contract's own API.
#[derive(serde::Serialize)]
struct PotView
{
    id: String,
    status: String,
    listed: bool,
    /// The viewer's own seat: `host`, `opponent` or `None`.
    seat: Option<&'static str>,
    host_name: String,
    host_elo: u16,
    host_deposit: String,
    host_risk: String,
    host_online: bool,
    opponent_name: Option<String>,
    opponent_elo: Option<u16>,
    opponent_deposit: String,
    opponent_risk: String,
    /// Whether somebody is depositing right now.
    seat_taken: bool,
    /// Whether the seat is held for the viewer's own deposit.
    holding: bool,
    refundable_at: u64,
    /// `host`, `opponent` or `draw`.
    result: Option<&'static str>,
    /// The game server to join. Only for the match's players.
    game_id: Option<String>,
    /// The signed result, which any player of the match can submit. Only for them.
    signature: Option<String>,
    /// The winner's address in the signed result, or `None` for a draw.
    winner: Option<String>,
    transaction: Option<String>,
}

pub fn router<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/pots/config", get(config))
        .route("/pots", get(list).post(create))
        .route("/pots/mine", get(mine))
        .route("/pots/:id", get(show))
        .route("/pots/:id/join", post(join))
        .route("/pots/:id/release", post(release))
        .route("/pots/:id/check", post(check))
        .route("/1v1/pot", get(wait))
}

fn enabled(pots: PotsExtension) -> Result<Arc<Pots>, Refusal>
{
    pots.ok_or((StatusCode::NOT_FOUND, "Games for USDC are not available here."))
}

fn failed(e: String) -> Refusal
{
    error!("Pot request failed: {}", e);
    (StatusCode::INTERNAL_SERVER_ERROR, FAILED)
}

fn view(pots: &Pots, record: Record, wallet: Option<&str>) -> PotView
{
    let is = |player: Option<&String>| wallet.is_some() && player.map(String::as_str) == wallet;
    let seat = if is(Some(&record.host)) {
        Some("host")
    } else if is(record.opponent.as_ref()) {
        Some("opponent")
    } else {
        None
    };
    let is_player = seat.is_some();
    let winner = match record.result {
        Some(Winner::Host) => Some(record.host.clone()),
        Some(Winner::Opponent) => record.opponent.clone(),
        _ => None,
    };
    PotView {
        host_online: pots.host_online(&record.id),
        game_id: is_player.then(|| pots.game_of(&record.id)).flatten(),
        seat,
        status: record.status,
        listed: record.listed,
        host_name: record.host_name,
        host_elo: record.host_elo,
        host_deposit: record.host_deposit.to_string(),
        host_risk: record.host_risk.to_string(),
        opponent_name: record.opponent_name,
        opponent_elo: record.opponent_elo,
        opponent_deposit: record.opponent_deposit.to_string(),
        opponent_risk: record.opponent_risk.to_string(),
        holding: is(record.held_by.as_ref()),
        seat_taken: record.held_by.is_some() && !is(record.held_by.as_ref()),
        refundable_at: record.refundable_at,
        result: record.result.map(store::result_name),
        signature: record.signature.filter(|_| is_player),
        winner,
        transaction: record.transaction,
        id: record.id,
    }
}

/// The wallet behind a request, if it has one.
async fn known_wallet(
    auth: &Arc<AuthState>,
    headers: &HeaderMap,
) -> Result<Option<String>, Refusal>
{
    let refuse = |status| (status, FAILED);
    let Some(session) = current_session(auth, headers).await.map_err(refuse)? else {
        return Ok(None);
    };
    let account = blocking(auth, move |pool| store::wallet_and_name(pool, &session.uid)).await;
    Ok(account.map_err(refuse)?.and_then(|(wallet, _)| wallet))
}

/// The player ID and wallet of somebody who may play for USDC.
async fn require_wallet(
    auth: &Arc<AuthState>,
    headers: &HeaderMap,
) -> Result<(String, String), Refusal>
{
    let uid = require_session(auth, headers).await?;
    let key = uid.clone();
    let account = blocking(auth, move |pool| store::wallet_and_name(pool, &key))
        .await
        .map_err(|status| (status, FAILED))?;
    match account.unwrap_or_default() {
        (None, _) => Err((StatusCode::FORBIDDEN, "Link a wallet to play for USDC.")),
        (_, None) => Err((StatusCode::FORBIDDEN, "Choose a name before you play for USDC.")),
        (Some(wallet), Some(_)) => Ok((uid, wallet)),
    }
}

/// Fails while the contract takes no deposits.
async fn require_escrow(pots: &Pots) -> Result<(), Refusal>
{
    let escrow = pots.escrow_status().await.ok_or(UNAVAILABLE)?;
    if escrow.paused {
        return Err((StatusCode::SERVICE_UNAVAILABLE, "Games for USDC are paused right now."));
    }
    Ok(())
}

async fn pot_seat(
    auth: &Arc<AuthState>,
    headers: &HeaderMap,
    address: SocketAddr,
    request: SeatRequest,
) -> Result<Seat, Refusal>
{
    let (uid, wallet) = require_wallet(auth, headers).await?;
    let player = take_seat(auth, &uid, request).await?.player;
    Ok(Seat {
        wallet,
        elo: player.elo().round() as u16,
        tanks: player.tanks,
        ip: client_ip(address.ip(), headers, PRODUCTION),
    })
}

/// A player can only be in one game for USDC at a time.
async fn require_no_game(pots: &Pots, wallet: &str, hosting: bool) -> Result<(), Refusal>
{
    let key = wallet.to_string();
    let games = pots
        .db(move |pool| store::of_player(pool, &key, unix_now()))
        .await
        .map_err(failed)?;
    if games.iter().any(|game| game.status == "playing") {
        return Err((StatusCode::CONFLICT, "Finish your current game for USDC first."));
    }
    if hosting && games.iter().any(|game| game.status == "open" && game.host == wallet) {
        return Err((StatusCode::CONFLICT, "You already have an open game. Cancel it first."));
    }
    Ok(())
}

async fn config(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(pots): Extension<PotsExtension>,
    headers: HeaderMap,
) -> Result<Json<ConfigResponse>, Refusal>
{
    let Some(pots) = pots else {
        return Ok(Json(ConfigResponse { enabled: false, escrow: None, wallet: None }));
    };
    let wallet = known_wallet(&auth, &headers).await?;
    Ok(Json(ConfigResponse { enabled: true, escrow: pots.escrow_status().await, wallet }))
}

async fn list(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(pots): Extension<PotsExtension>,
    headers: HeaderMap,
) -> Result<Json<Vec<PotView>>, Refusal>
{
    let pots = enabled(pots)?;
    let wallet = known_wallet(&auth, &headers).await?;
    let games = pots.db(|pool| store::listed(pool, unix_now())).await.map_err(failed)?;
    let games = games
        .into_iter()
        .filter(|game| pots.host_online(&game.id))
        .take(MAX_SHOWN)
        .map(|game| view(&pots, game, wallet.as_deref()))
        .collect();
    Ok(Json(games))
}

async fn mine(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(pots): Extension<PotsExtension>,
    headers: HeaderMap,
) -> Result<Json<Vec<PotView>>, Refusal>
{
    let pots = enabled(pots)?;
    let Some(wallet) = known_wallet(&auth, &headers).await? else {
        return Ok(Json(Vec::new()));
    };
    let key = wallet.clone();
    let games = pots
        .db(move |pool| store::of_player(pool, &key, unix_now()))
        .await
        .map_err(failed)?;
    Ok(Json(games.into_iter().map(|game| view(&pots, game, Some(&wallet))).collect()))
}

/// Finds a match that the player may see. Before the deposit, only its host may.
async fn find(pots: &Pots, id: &str, wallet: Option<&str>) -> Result<Record, Refusal>
{
    let key = id.to_string();
    let record = pots.db(move |pool| store::find(pool, &key, unix_now())).await.map_err(failed)?;
    record
        .filter(|record| record.status != "new" || Some(record.host.as_str()) == wallet)
        .ok_or(NOT_FOUND)
}

async fn show(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(pots): Extension<PotsExtension>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<PotView>, Refusal>
{
    let pots = enabled(pots)?;
    let wallet = known_wallet(&auth, &headers).await?;
    let record = find(&pots, &id, wallet.as_deref()).await?;
    Ok(Json(view(&pots, record, wallet.as_deref())))
}

/// Records a new match and signs its host's ticket. It opens once the deposit is confirmed.
async fn create(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(pots): Extension<PotsExtension>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<CreateRequest>,
) -> Result<Json<TicketResponse>, Refusal>
{
    let pots = enabled(pots)?;
    let seat = pot_seat(&auth, &headers, address, body.seat).await?;
    require_escrow(&pots).await?;
    require_no_game(&pots, &seat.wallet, true).await?;

    let id = format!("0x{}", random_hex::<32>());
    let (key, host) = (id.clone(), seat.clone());
    let created = pots
        .db(move |pool| store::create(pool, &key, &host, body.listed, unix_now()))
        .await
        .map_err(failed)?;
    if !created {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            "You have too many games waiting for a deposit. Please try again in a few minutes.",
        ));
    }
    // Watched first, so that no ticket is ever out without somebody looking for its deposit.
    pots.watch(&id, unix_now() + HOLD);
    let ticket = pots.settler.ticket(&id, &seat.wallet, HOST_SEAT, seat.elo).await;
    let ticket = ticket.map_err(|e| {
        error!("Could not get a host's ticket: {:?}", e);
        UNAVAILABLE
    })?;
    Ok(Json(TicketResponse { id, elo: seat.elo, ticket }))
}

/// Holds the opponent's seat and signs their ticket. The game starts once the deposit is
/// confirmed.
async fn join(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(pots): Extension<PotsExtension>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<SeatRequest>,
) -> Result<Json<TicketResponse>, Refusal>
{
    let pots = enabled(pots)?;
    let seat = pot_seat(&auth, &headers, address, body).await?;
    require_escrow(&pots).await?;
    let record = find(&pots, &id, Some(&seat.wallet)).await?;
    require_no_game(&pots, &seat.wallet, false).await?;
    if record.status == "open" && record.host != seat.wallet && !pots.host_online(&id) {
        return Err((StatusCode::CONFLICT, "The host is away. Please try again in a moment."));
    }

    // The host may have cancelled without telling the server.
    let chain = pots.settler.chain_match(&id).await.map_err(|e| {
        error!("Could not check a match before a ticket: {:?}", e);
        UNAVAILABLE
    })?;
    let not_open = (StatusCode::CONFLICT, "This game is no longer open.");
    if chain.status != ChainStatus::Open {
        pots.watch(&id, 0);
        return Err(not_open);
    }

    let (key, opponent) = (id.clone(), seat.clone());
    let outcome =
        pots.db(move |pool| store::hold(pool, &key, &opponent, unix_now())).await.map_err(failed)?;
    let elo = match outcome {
        HoldOutcome::Held(elo) => elo,
        HoldOutcome::NotOpen => return Err(not_open),
        HoldOutcome::OwnMatch => {
            return Err((StatusCode::CONFLICT, "You cannot join your own game."));
        }
        HoldOutcome::Taken => {
            return Err((
                StatusCode::CONFLICT,
                "Another player is joining this game. Please try again in a few minutes.",
            ));
        }
        HoldOutcome::TooMany => {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                "You have tried to join too often without a deposit. Please choose another game.",
            ));
        }
    };
    pots.watch(&id, unix_now() + HOLD);
    match pots.settler.ticket(&id, &seat.wallet, OPPONENT_SEAT, elo).await {
        Ok(ticket) => Ok(Json(TicketResponse { id, elo, ticket })),
        Err(e) => {
            error!("Could not get an opponent's ticket: {:?}", e);
            let _ = pots.db(move |pool| store::release(pool, &id, &seat.wallet)).await;
            Err(UNAVAILABLE)
        }
    }
}

async fn release(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(pots): Extension<PotsExtension>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, Refusal>
{
    let pots = enabled(pots)?;
    let (_, wallet) = require_wallet(&auth, &headers).await?;
    pots.db(move |pool| store::release(pool, &id, &wallet)).await.map_err(failed)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Follows a match for a minute, because one of its players says that something changed.
async fn check(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(pots): Extension<PotsExtension>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, Refusal>
{
    let pots = enabled(pots)?;
    let (_, wallet) = require_wallet(&auth, &headers).await?;
    let record = find(&pots, &id, Some(&wallet)).await?;
    if record.host != wallet && record.held_by.as_ref() != Some(&wallet) {
        return Err(NOT_FOUND);
    }
    if matches!(record.status.as_str(), "new" | "open") {
        pots.watch(&id, unix_now() + CHECK_TIME);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Keeps the host's connection open until an opponent has paid.
async fn wait(
    ws: WebSocketUpgrade,
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(pots): Extension<PotsExtension>,
    headers: HeaderMap,
    Query(WaitQuery { id }): Query<WaitQuery>,
) -> Result<Response, Refusal>
{
    let pots = enabled(pots)?;
    let (_, wallet) = require_wallet(&auth, &headers).await?;
    let record = find(&pots, &id, Some(&wallet)).await?;
    if record.host != wallet || !matches!(record.status.as_str(), "new" | "open" | "playing") {
        return Err(NOT_FOUND);
    }
    let games = pots.wait(&id);
    Ok(ws.on_upgrade(move |socket| async move {
        hold(socket, games).await;
        pots.forget_absent_hosts();
    }))
}
