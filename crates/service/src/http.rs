//! A blocking HTTP GET for the covers.

use std::io::Cursor;
use std::time::Duration;

use crate::{covers, source};

/// The time one request may take.
pub const TIMEOUT: Duration = Duration::from_secs(15);

/// A blocking `covers::Get` on its own current-thread runtime. Call it from a plain thread,
/// never inside an async runtime.
pub struct BlockingGet {
    rt: tokio::runtime::Runtime,
    client: reqwest::Client,
}

impl BlockingGet {
    /// # Errors
    /// The runtime or the client cannot be built.
    pub fn new() -> std::io::Result<BlockingGet> {
        BlockingGet::with(source::http_client())
    }

    /// # Errors
    /// The runtime or the client cannot be built.
    pub fn with(b: reqwest::ClientBuilder) -> std::io::Result<BlockingGet> {
        let client = b
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(std::io::Error::other)?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        Ok(BlockingGet { rt, client })
    }

    /// One GET, no redirect; the body is cut once longer than `covers::MAX_BYTES`.
    ///
    /// # Errors
    /// The text of a failed request.
    pub fn get(&self, url: &str) -> Result<covers::Reply, String> {
        self.rt.block_on(async {
            let mut resp = self
                .client
                .get(url)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();
            let content_type = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let mut buf: Vec<u8> = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
                buf.extend_from_slice(&chunk);
                if buf.len() as u64 > covers::MAX_BYTES {
                    break;
                }
            }
            Ok(covers::Reply {
                status,
                content_type,
                body: Box::new(Cursor::new(buf)),
            })
        })
    }
}
