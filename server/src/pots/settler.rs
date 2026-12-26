use std::time::Duration;

/// Longer than the service waits for a transaction.
const RESULT_TIMEOUT: Duration = Duration::from_secs(60);
const TIMEOUT: Duration = Duration::from_secs(10);

pub const HOST_SEAT: u8 = 1;
pub const OPPONENT_SEAT: u8 = 2;

/// What the contract accepts now. Amounts are strings, because JavaScript reads them too.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct EscrowStatus
{
    pub chain_id: u64,
    pub escrow: String,
    pub usdc: String,
    pub min_deposit: String,
    pub max_deposit: String,
    pub paused: bool,
}

/// A signed permission to take a seat.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct Ticket
{
    pub expires_at: u64,
    pub signature: String,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChainStatus
{
    None,
    Open,
    Active,
    Settled,
    Cancelled,
}

fn amount<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error>
{
    let text: String = serde::Deserialize::deserialize(deserializer)?;
    text.parse().map_err(serde::de::Error::custom)
}

/// A match on the chain, as of 3 confirmations.
#[derive(Clone, Debug, serde::Deserialize)]
pub struct ChainMatch
{
    pub status: ChainStatus,
    #[serde(deserialize_with = "amount")]
    pub host_deposit: u64,
    #[serde(deserialize_with = "amount")]
    pub host_risk: u64,
    pub opponent: Option<String>,
    #[serde(deserialize_with = "amount")]
    pub opponent_deposit: u64,
    #[serde(deserialize_with = "amount")]
    pub opponent_risk: u64,
    pub refundable_at: u64,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct Settlement
{
    /// `signed`, `submitted` or `settled`. Only the last one is final.
    pub state: String,
    pub signature: String,
    pub transaction: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum SettlerError
{
    /// The chain's state does not allow the request.
    Conflict(String),
    /// The service or the chain cannot be reached.
    Unavailable(String),
}

/// The signing service, which holds the keys and talks to the chain.
pub struct Settler
{
    url: String,
    secret: String,
    client: reqwest::Client,
}

impl Settler
{
    pub fn new(url: String, secret: String) -> Self
    {
        // A proxy from the environment must never see the secret.
        let client = reqwest::Client::builder().no_proxy().build();
        Settler {
            url: url.trim_end_matches('/').to_string(),
            secret,
            client: client.expect("The HTTP client has valid settings."),
        }
    }

    async fn send<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: Option<serde_json::Value>,
        timeout: Duration,
    ) -> Result<T, SettlerError>
    {
        let unavailable = |e: reqwest::Error| SettlerError::Unavailable(e.to_string());
        let url = format!("{}{path}", self.url);
        let request = match body {
            Some(body) => self
                .client
                .post(url)
                .header("Content-Type", "application/json")
                .body(body.to_string()),
            None => self.client.get(url),
        };
        let response = request.bearer_auth(&self.secret).timeout(timeout).send().await.map_err(unavailable)?;
        let status = response.status().as_u16();
        let text = response.text().await.map_err(unavailable)?;
        match status {
            200 => serde_json::from_str(&text).map_err(|e| {
                SettlerError::Unavailable(format!("unexpected answer to {path}: {e}"))
            }),
            409 => Err(SettlerError::Conflict(text)),
            _ => Err(SettlerError::Unavailable(format!("{status} for {path}: {text}"))),
        }
    }

    pub async fn status(&self) -> Result<EscrowStatus, SettlerError>
    {
        self.send("/status", None, TIMEOUT).await
    }

    pub async fn ticket(
        &self,
        id: &str,
        player: &str,
        seat: u8,
        elo: u16,
    ) -> Result<Ticket, SettlerError>
    {
        let body = serde_json::json!({ "id": id, "player": player, "seat": seat, "elo": elo });
        self.send("/ticket", Some(body), TIMEOUT).await
    }

    pub async fn chain_match(&self, id: &str) -> Result<ChainMatch, SettlerError>
    {
        self.send(&format!("/match/{id}"), None, TIMEOUT).await
    }

    /// Signs and submits a result. `None` is a draw. Safe to repeat with the same winner.
    pub async fn settle(&self, id: &str, winner: Option<&str>) -> Result<Settlement, SettlerError>
    {
        let body = serde_json::json!({ "id": id, "winner": winner });
        self.send("/result", Some(body), RESULT_TIMEOUT).await
    }
}
