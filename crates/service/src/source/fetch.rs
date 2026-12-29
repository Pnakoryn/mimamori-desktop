//! The sources' rate-limited GET (#95), Go's `fetch` and `get` of the nyaa and `SubsPlease`
//! clients: a limiter slot before every request, backoff on 429 and 5xx, at most 8 MiB of
//! a body read, HTML and protection pages reported as `Error::Blocked`.

use std::time::Duration;

use super::{Cancel, Error, Limiter, Now, is_protection_page, looks_like_html, parse_retry_after};

/// The `Accept` header of both feeds.
pub(crate) const ACCEPT: &str = "application/rss+xml, application/xml;q=0.9, */*;q=0.1";
/// Go's `maxBody`: the rest of a longer body is not read.
pub(crate) const MAX_BODY: usize = 8 << 20;
/// Go's `maxBackoff`.
const MAX_BACKOFF: Duration = Duration::from_secs(120);

/// What one fetch uses of its client.
pub(crate) struct Fetch<'a> {
    /// The adapter's name, the prefix of its error texts.
    pub name: &'a str,
    pub http: &'a reqwest::Client,
    pub user_agent: &'a str,
    pub limiter: &'a Limiter,
    pub cancel: &'a Cancel,
    pub now: &'a Now,
    pub max_retries: u32,
    /// The first backoff step; it doubles per retry.
    pub backoff: Duration,
}

impl Fetch<'_> {
    /// The body of a 200 answer that is not HTML.
    ///
    /// # Errors
    /// `Error::Cancelled` from the limiter, `Error::Blocked`, `Error::Status` (after the
    /// retries for 429 and 5xx), or `Error::Http` for a transport or read failure.
    pub(crate) async fn get(&self, url: &str) -> Result<Vec<u8>, Error> {
        let mut backoff = self.backoff;
        let mut attempt = 0u32;
        loop {
            self.limiter.wait(self.cancel).await?;
            let (body, status, retry_after) = self.once(url).await?;
            if status == 200 {
                if looks_like_html(&body) {
                    return Err(Error::Blocked);
                }
                return Ok(body);
            }
            if is_protection_page(&body) {
                return Err(Error::Blocked);
            }
            if status == 429 || status >= 500 {
                if attempt >= self.max_retries {
                    return Err(Error::Status(status));
                }
                self.limiter
                    .delay(backoff.max(retry_after).min(MAX_BACKOFF));
                backoff = backoff.saturating_mul(2);
                attempt += 1;
                continue;
            }
            return Err(Error::Status(status));
        }
    }

    /// One GET: the body (at most `MAX_BODY`), the status and the `Retry-After` wait.
    async fn once(&self, url: &str) -> Result<(Vec<u8>, u16, Duration), Error> {
        let mut resp = self
            .http
            .get(url)
            .header(reqwest::header::USER_AGENT, self.user_agent)
            .header(reqwest::header::ACCEPT, ACCEPT)
            .send()
            .await
            .map_err(|e| Error::Http(format!("{}: request: {e}", self.name)))?;
        let mut body = Vec::new();
        while body.len() < MAX_BODY {
            match resp.chunk().await {
                Ok(Some(c)) => body.extend_from_slice(&c),
                Ok(None) => break,
                Err(e) => return Err(Error::Http(format!("{}: read response: {e}", self.name))),
            }
        }
        body.truncate(MAX_BODY);
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let retry_after = parse_retry_after(retry_after, (self.now)());
        Ok((body, resp.status().as_u16(), retry_after))
    }
}
