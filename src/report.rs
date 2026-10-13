//! Reports every reading to brdtv, the service that keeps the history this board cannot.
//!
//! A plain consumer of [`env_pro::subscribe`], not a notifier. A reading is state: a failed
//! `POST` is logged and dropped, because the next sample supersedes it — no outbox, no retry.
//! With the link down the latest sample is held and goes out the moment the link is up, so the
//! first report follows DHCP rather than the next sample. It carries no policy, so `app.rs` is
//! not involved, and it stays off the LED: the sample blink and Telegram's colors keep their
//! meaning.
//!
//! The URL may be `http://` or `https://`. Certificate verification is off for the same reason
//! as Telegram's — see "TLS" in `docs/telegram-bot.md`.

use alloc::{format, string::String};
use core::{fmt::Write as _, future::pending};

use embassy_net::{
    Stack,
    dns::DnsSocket,
    tcp::client::{TcpClient, TcpClientState},
};
use embassy_time::{Duration, with_timeout};
use esp_hal::rng::Rng;
use reqwless::{
    client::{HttpClient, TlsConfig, TlsVerify},
    headers::ContentType,
    request::{Method, RequestBuilder as _},
};
use static_cell::StaticCell;

use crate::{
    config,
    env_pro::{self, EnvData},
};

#[embassy_executor::task]
pub async fn report_task(stack: Stack<'static>) {
    let config = config::config();

    if config.report_url.is_empty() || config.report_token.is_empty() {
        log::warn!("Report not configured — set REPORT_URL and REPORT_TOKEN in .env");
        // Park instead of returning, the way `telegram_task` does unconfigured.
        return pending().await;
    }

    let mut readings = env_pro::subscribe();
    let mut reporter = Reporter::new(stack, config.report_url, config.report_token);

    loop {
        let reading = readings.changed().await;

        if !stack.is_config_up() {
            log::debug!("Report: link down, holding {:.1}C", reading.temperature);
            stack.wait_config_up().await;
        }
        let reading = readings.try_changed().unwrap_or(reading);

        match reporter.send(&reading).await {
            Ok(()) => log::info!("Report: sent {:.1}C", reading.temperature),
            Err(e) => log::warn!("Report: {e}"),
        }
    }
}

/// The reply is a short JSON object; RX is sized for the TLS certificate flight instead.
const TCP_TX: usize = 1536;
const TCP_RX: usize = 4096;

/// Whole-request budget: DNS, TCP, the TLS handshake and the exchange itself.
const SEND_TIMEOUT: Duration = Duration::from_secs(30);

/// Give up on a socket that goes quiet well before [`SEND_TIMEOUT`] would.
const SOCKET_TIMEOUT: Duration = Duration::from_secs(10);

/// brdtv's ingest endpoint: one JSON `POST` per reading, behind a bearer token.
struct Reporter {
    url: &'static str,
    /// The whole `Authorization` value. Carries the token — never log it.
    auth: String,
    tcp: TcpClient<'static, 1, TCP_TX, TCP_RX>,
    dns: DnsSocket<'static>,
    tls_rx: &'static mut [u8],
    tls_tx: &'static mut [u8],
    headers: &'static mut [u8],
}

impl Reporter {
    fn new(stack: Stack<'static>, url: &'static str, token: &str) -> Self {
        // `.bss`, not the heap, like Telegram's: the linker refuses the image if DRAM runs out.
        static TLS_RX: StaticCell<[u8; 16640]> = StaticCell::new();
        static TLS_TX: StaticCell<[u8; 4096]> = StaticCell::new();
        static HEADERS: StaticCell<[u8; 1024]> = StaticCell::new();
        static SOCKETS: StaticCell<TcpClientState<1, TCP_TX, TCP_RX>> = StaticCell::new();

        let mut tcp = TcpClient::new(stack, SOCKETS.init(TcpClientState::new()));
        tcp.set_timeout(Some(SOCKET_TIMEOUT));

        Self {
            url,
            auth: format!("Bearer {token}"),
            tcp,
            dns: DnsSocket::new(stack),
            tls_rx: TLS_RX.init([0; 16640]),
            tls_tx: TLS_TX.init([0; 4096]),
            headers: HEADERS.init([0; 1024]),
        }
    }

    async fn send(&mut self, reading: &EnvData) -> Result<(), SendError> {
        let body = json(reading);

        with_timeout(SEND_TIMEOUT, self.request(&body))
            .await
            .unwrap_or(Err(SendError::Timeout))
    }

    async fn request(&mut self, body: &str) -> Result<(), SendError> {
        let Self {
            url,
            auth,
            tcp,
            dns,
            tls_rx,
            tls_tx,
            headers,
        } = self;

        // `reqwless` derives the session's randomness from this seed; the RNG is true with RF on.
        let rng = Rng::new();
        let seed = (u64::from(rng.random()) << 32) | u64::from(rng.random());

        // A named binding: the request borrows the slice until the response is read.
        let extra = [
            ("Authorization", auth.as_str()),
            // The socket is dropped before its FIN leaves; the server has to hang up instead.
            ("Connection", "close"),
        ];

        let tls = TlsConfig::new(seed, &mut tls_rx[..], &mut tls_tx[..], TlsVerify::None);
        let mut client = HttpClient::new_with_tls(tcp, dns, tls);

        let mut request = client
            .request(Method::POST, url)
            .await
            .map_err(SendError::Http)?
            .headers(&extra)
            .content_type(ContentType::ApplicationJson)
            .body(body.as_bytes());
        let response = request
            .send(&mut headers[..])
            .await
            .map_err(SendError::Http)?;

        if response.status.is_successful() {
            Ok(())
        } else {
            Err(SendError::Status(response.status.0))
        }
    }
}

/// `{"temperature":21.50,"humidity":40.10,"pressure":1001.20,"gas_resistance":12345.00}`
fn json(reading: &EnvData) -> String {
    let fields = [
        ("temperature", Some(reading.temperature)),
        ("humidity", Some(reading.humidity)),
        ("pressure", Some(reading.pressure)),
        ("gas_resistance", reading.gas_resistance),
    ];

    let mut json = String::new();
    for (index, (name, value)) in fields.into_iter().enumerate() {
        json.push(if index == 0 { '{' } else { ',' });
        // JSON has no NaN or infinity, and a gas reading that is missing is not a zero.
        let _ = match value.filter(|value| value.is_finite()) {
            Some(value) => write!(json, "\"{name}\":{value:.2}"),
            None => write!(json, "\"{name}\":null"),
        };
    }
    json.push('}');
    json
}

enum SendError {
    Timeout,
    Http(reqwless::Error),
    /// brdtv answered, and said no.
    Status(u16),
}

impl core::fmt::Display for SendError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Timeout => write!(f, "no answer within {}s", SEND_TIMEOUT.as_secs()),
            Self::Http(e) => write!(f, "{e}"),
            Self::Status(status) => write!(f, "HTTP {status}"),
        }
    }
}
