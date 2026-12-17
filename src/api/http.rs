use std::io::{BufRead, BufReader, Read};
use std::time::Duration;

use serde_json::Value;
use ureq::http::HeaderValue;

use super::{Error, Provider};

const FRAME_BYTES: u64 = 16 * 1024 * 1024;

pub(super) struct Client {
    pub(super) agent: ureq::Agent,
    origin: String,
    provider: Provider,
    auth: HeaderValue,
}

impl Client {
    pub(super) fn new(provider: Provider, key: &str) -> Result<Self, Error> {
        let origin = match provider {
            Provider::Claude => "https://api.anthropic.com",
            Provider::Codex => "https://api.openai.com",
            Provider::Agy => "https://generativelanguage.googleapis.com",
        };
        Self::build(provider, origin.into(), key, true)
    }

    #[cfg(test)]
    pub(super) fn local(
        provider: Provider,
        address: std::net::SocketAddr,
        key: &str,
    ) -> Result<Self, Error> {
        assert!(address.ip().is_loopback());
        Self::build(provider, format!("http://{address}"), key, false)
    }

    fn build(provider: Provider, origin: String, key: &str, https: bool) -> Result<Self, Error> {
        if key.is_empty() || key.bytes().any(|byte| !byte.is_ascii_graphic()) {
            return Err(Error::Credentials);
        }
        let mut auth = if provider == Provider::Codex {
            HeaderValue::from_str(&format!("Bearer {key}"))
        } else {
            HeaderValue::from_str(key)
        }
        .map_err(|_| Error::Credentials)?;
        auth.set_sensitive(true);
        let agent = ureq::Agent::config_builder()
            .https_only(https)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .proxy(None)
            .timeout_resolve(Some(Duration::from_secs(5)))
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_per_call(Some(Duration::from_secs(300)))
            .timeout_per_read(Some(Duration::from_secs(60)))
            .timeout_per_write(Some(Duration::from_secs(30)))
            .build()
            .into();
        Ok(Self {
            agent,
            origin,
            provider,
            auth,
        })
    }

    fn headers<S>(&self, request: ureq::RequestBuilder<S>) -> ureq::RequestBuilder<S> {
        match self.provider {
            Provider::Claude => request
                .header("x-api-key", self.auth.clone())
                .header("anthropic-version", "2023-06-01"),
            Provider::Codex => request.header("authorization", self.auth.clone()),
            Provider::Agy => request.header("x-goog-api-key", self.auth.clone()),
        }
    }

    fn checked(
        result: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<ureq::Body, Error> {
        let response = result.map_err(|_| Error::Network)?;
        let status = response.status();
        if status.is_success() {
            return Ok(response.into_body());
        }
        // Corpos de erro podem incluir a chave, os anexos ou o conteúdo da conversa.
        Err(match status.as_u16() {
            300..=399 => Error::Redirect,
            401 | 403 => Error::Unauthorized,
            402 => Error::Billing,
            429 => Error::RateLimit,
            500..=599 => Error::Network,
            value => Error::Http(value),
        })
    }

    pub(super) fn get(&self, path: &str, query: Option<(&str, &str)>) -> Result<Value, Error> {
        let request = self.headers(self.agent.get(format!("{}{}", self.origin, path)));
        let request = if let Some((key, value)) = query {
            request.query(key, value)
        } else {
            request
        };
        Self::checked(request.call())?
            .read_json()
            .map_err(|_| Error::Protocol)
    }

    pub(super) fn post(&self, path: &str, payload: &Value) -> Result<Value, Error> {
        let request = self.headers(self.agent.post(format!("{}{}", self.origin, path)));
        Self::checked(request.send_json(payload))?
            .read_json()
            .map_err(|_| Error::Protocol)
    }

    pub(super) fn stream(
        &self,
        path: &str,
        payload: &Value,
        mut frame: impl FnMut(Value) -> Result<bool, Error>,
    ) -> Result<(), Error> {
        let request = self
            .headers(self.agent.post(format!("{}{}", self.origin, path)))
            .header("accept", "text/event-stream");
        let body = Self::checked(request.send_json(payload))?;
        let mut reader = BufReader::new(body.into_reader());
        let mut data = String::new();
        let mut line = String::new();
        loop {
            line.clear();
            let size = (&mut reader)
                .take(FRAME_BYTES + 1)
                .read_line(&mut line)
                .map_err(|_| Error::Network)?;
            if size as u64 > FRAME_BYTES {
                return Err(Error::Protocol);
            }
            let line = line.trim_end_matches(['\r', '\n']);
            if size == 0 || line.is_empty() {
                if !data.is_empty() {
                    let payload = data.trim_end_matches('\n');
                    if payload != "[DONE]" {
                        let event = serde_json::from_str(payload).map_err(|_| Error::Protocol)?;
                        if frame(event)? {
                            return Ok(());
                        }
                    }
                    data.clear();
                }
                if size == 0 {
                    return Err(Error::Network);
                }
            } else if let Some(value) = line.strip_prefix("data:") {
                if (data.len() + value.len() + 1) as u64 > FRAME_BYTES {
                    return Err(Error::Protocol);
                }
                data.push_str(value.strip_prefix(' ').unwrap_or(value));
                data.push('\n');
            }
        }
    }
}
