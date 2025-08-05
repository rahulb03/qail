//! SCRAM-SHA-256 Authentication
//!
//! Implements the SASL SCRAM-SHA-256 authentication mechanism for PostgreSQL.
//! Reference: RFC 5802, PostgreSQL SASL documentation.

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use hmac::{Hmac, Mac};
use rand::RngExt;
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;
const GS2_HEADER_NO_CHANNEL_BINDING: &str = "n,,";
const GS2_HEADER_TLS_SERVER_END_POINT: &str = "p=tls-server-end-point,,";

/// SCRAM-SHA-256 client state machine.
pub struct ScramClient {
    username: String,
    password: String,
    /// Client nonce (random)
    client_nonce: String,
    /// Combined nonce (client + server)
    combined_nonce: Option<String>,
    /// Salt from server
    salt: Option<Vec<u8>>,
    /// Iteration count from server
    iterations: Option<u32>,
    /// Auth message for signature verification
    auth_message: Option<String>,
    /// Salted password (cached for verification)
    salted_password: Option<Vec<u8>>,
    /// Channel binding bytes for SCRAM-SHA-256-PLUS (`tls-server-end-point`).
    channel_binding_data: Option<Vec<u8>>,
    /// GS2 header prefix (`n,,` or `p=tls-server-end-point,,`).
    gs2_header: &'static str,
}

impl ScramClient {
    /// Create a new SCRAM client for authentication.
    pub fn new(username: &str, password: &str) -> Self {
        Self::new_inner(username, password, None)
    }

    /// Create a SCRAM client using `tls-server-end-point` channel binding.
    pub fn new_with_tls_server_end_point(
        username: &str,
        password: &str,
        channel_binding_data: Vec<u8>,
    ) -> Self {
        Self::new_inner(username, password, Some(channel_binding_data))
    }

    fn new_inner(username: &str, password: &str, channel_binding_data: Option<Vec<u8>>) -> Self {
        let mut rng = rand::rng();
        let nonce: String = (0..24)
            .map(|_| {
                let idx = rng.random_range(0..62);
                let chars = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
                chars[idx] as char
            })
            .collect();

        Self {
            username: username.to_string(),
            password: password.to_string(),
            client_nonce: nonce,
            combined_nonce: None,
            salt: None,
            iterations: None,
            auth_message: None,
            salted_password: None,
            gs2_header: if channel_binding_data.is_some() {
                GS2_HEADER_TLS_SERVER_END_POINT
            } else {
                GS2_HEADER_NO_CHANNEL_BINDING
            },
            channel_binding_data,
        }
    }

    /// Format: `n,,n=<user>,r=<nonce>`
    pub fn client_first_message(&self) -> Vec<u8> {
        // client-first-message = gs2-header + client-first-message-bare
        let msg = format!(
            "{}n={},r={}",
            self.gs2_header, self.username, self.client_nonce
        );
        msg.into_bytes()
    }

    /// Get the client-first-message-bare (for auth message construction).
    fn client_first_message_bare(&self) -> String {
        format!("n={},r={}", self.username, self.client_nonce)
    }

    fn channel_binding_input(&self) -> Vec<u8> {
        let binding_len = self.channel_binding_data.as_ref().map_or(0, Vec::len);
        let mut input = Vec::with_capacity(self.gs2_header.len() + binding_len);
        input.extend_from_slice(self.gs2_header.as_bytes());
        if let Some(data) = &self.channel_binding_data {
            input.extend_from_slice(data);
        }
        input
    }

    /// Process the server-first-message and generate client-final-message.
    /// Server-first-message format: `r=<nonce>,s=<salt>,i=<iterations>`
    pub fn process_server_first(&mut self, server_msg: &[u8]) -> Result<Vec<u8>, String> {
        let server_str =
            std::str::from_utf8(server_msg).map_err(|_| "Invalid UTF-8 in server message")?;

        let mut nonce = None;
        let mut salt = None;
        let mut iterations = None;

        for part in server_str.split(',') {
            if let Some(value) = part.strip_prefix("r=") {
                nonce = Some(value.to_string());
            } else if let Some(value) = part.strip_prefix("s=") {
                salt = Some(BASE64.decode(value).map_err(|_| "Invalid salt base64")?);
            } else if let Some(value) = part.strip_prefix("i=") {
                iterations = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| "Invalid iteration count")?,
                );
            }
        }

        let nonce = nonce.ok_or("Missing nonce in server message")?;
        let salt = salt.ok_or("Missing salt in server message")?;
        let iterations = iterations.ok_or("Missing iterations in server message")?;

        // R9-C: Enforce sane PBKDF2 iteration bounds.
        // Too low (< 4096): degrades key-stretching security.
        // Too high (> 100_000): CPU DoS — a rogue server could send i=999999999.
        if iterations < 4096 {
            return Err(format!(
                "SCRAM iteration count too low: {} (minimum 4096)",
                iterations,
            ));
        }
        if iterations > 100_000 {
            return Err(format!(
                "SCRAM iteration count too high: {} (maximum 100000)",
                iterations,
            ));
        }

        // Verify nonce starts with our client nonce
        if !nonce.starts_with(&self.client_nonce) {
            return Err("Server nonce doesn't contain client nonce".to_string());
        }

        self.combined_nonce = Some(nonce.clone());
        self.salt = Some(salt.clone());
