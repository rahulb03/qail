//! Payment provider trait — the abstraction over Xendit, Midtrans, DOKU, etc.
//!
//! Consumers implement `PaymentProvider` to connect the workflow engine
//! to their payment gateway. The workflow engine handles orchestration
//! (charge → wait for webhook → branch on result) while providers
//! handle the actual API communication.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

// ─── Order Origin ──────────────────────────────────────────────────

/// Source channel that created the order or checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderOrigin {
    /// Order was created from a WhatsApp conversation.
    WhatsApp,
    /// Order was created through an MCP/ChatGPT tool flow.
    Mcp,
    /// Order was created from a web checkout.
    Web,
    /// Order was created from the native iOS app.
    IosApp,
    /// Order was created from the native Android app.
    AndroidApp,
    /// Order was created by a direct API/backend integration.
    Api,
}

impl OrderOrigin {
    /// Parse an order origin from a workflow context string.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "whatsapp" | "wa" => Some(Self::WhatsApp),
            "mcp" | "chatgpt" | "chatgpt_mcp" | "chatgpt-mcp" => Some(Self::Mcp),
            "web" | "checkout" => Some(Self::Web),
            "ios" | "ios_app" | "ios-app" | "iphone" | "ipad" => Some(Self::IosApp),
            "android" | "android_app" | "android-app" => Some(Self::AndroidApp),
            "api" | "backend" => Some(Self::Api),
            _ => None,
        }
    }

    /// Stable lowercase value for logging, metadata, and provider payloads.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WhatsApp => "whatsapp",
            Self::Mcp => "mcp",
            Self::Web => "web",
            Self::IosApp => "ios_app",
            Self::AndroidApp => "android_app",
            Self::Api => "api",
        }
    }
}

// ─── Payment Kind ───────────────────────────────────────────────────

/// Supported payment provider types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaymentKind {
    /// Xendit payment provider.
    Xendit,
}

impl std::fmt::Display for PaymentKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PaymentKind::Xendit => write!(f, "xendit"),
        }
    }
}

// ─── Charge Request / Response ──────────────────────────────────────

/// Currency for payment amounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Currency {
    /// Indonesian Rupiah.
    #[default]
    IDR,
    /// US Dollar.
    USD,
    /// Philippine Peso.
    PHP,
    /// Thai Baht.
    THB,
    /// Malaysian Ringgit.
    MYR,
}

/// Request to create a payment charge.
///
/// The workflow engine populates this from context keys, then passes
/// it to the `PaymentProvider::create_charge()` implementation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChargeRequest {
    /// Amount in smallest currency unit (e.g. cents, IDR whole).
    pub amount: i64,
    /// Currency (defaults to IDR).
    pub currency: Currency,
    /// Unique reference for this charge (e.g. order ID, booking ID).
    pub reference_id: String,
    /// Human-readable description shown to payer.
    pub description: Option<String>,
    /// Desired payment method (e.g. "QRIS", "VIRTUAL_ACCOUNT", "CARD", "EWALLET").
    pub payment_method: Option<String>,
    /// Source channel that created the order or checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_origin: Option<OrderOrigin>,
    /// Stable idempotency key to pass through to the payment provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Return URL after payment (for redirect-based flows).
    pub return_url: Option<String>,
    /// Arbitrary metadata passed through to the provider.
    pub metadata: Option<serde_json::Value>,
}

/// Charge creation response from the payment provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChargeResponse {
    /// Provider-assigned charge/payment ID.
    pub charge_id: String,
    /// Current status of the charge.
    pub status: ChargeStatus,
    /// Redirect URL (for card/ewallet flows).
    pub redirect_url: Option<String>,
    /// QR code content string (for QRIS).
    pub qr_code: Option<String>,
    /// Virtual account number or payment code.
    pub payment_code: Option<String>,
    /// When this charge expires.
    pub expires_at: Option<String>,
    /// Raw provider response for internal debugging.
    ///
    /// Do not expose this field to chat, WhatsApp, email, or other user-facing
    /// channels. Use [`ChargeResponse::display_for`] instead.
    pub raw: Option<serde_json::Value>,
}

/// Payment details safe to show in chat or notification channels.
///
/// This intentionally omits provider `raw` data and cardholder data. For card
/// payments, expose only `redirect_url` and keep collection on the PSP page.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaymentDisplay {
    /// Provider-assigned charge/payment ID.
    pub charge_id: String,
    /// Current status of the charge.
    pub status: ChargeStatus,
    /// Amount in smallest currency unit (e.g. IDR whole).
    pub amount: i64,
    /// Currency.
    pub currency: Currency,
    /// Unique reference for this charge (e.g. order ID, booking ID).
    pub reference_id: String,
    /// Human-readable description shown to payer.
    pub description: Option<String>,
    /// Desired payment method (e.g. "QRIS", "VIRTUAL_ACCOUNT", "CARD", "EWALLET").
    pub payment_method: Option<String>,
    /// Source channel that created the order or checkout.
    pub order_origin: Option<OrderOrigin>,
    /// Redirect URL (for card/ewallet flows).
    pub redirect_url: Option<String>,
    /// QR code content string (for QRIS).
    pub qr_code: Option<String>,
    /// Virtual account number or payment code.
    pub payment_code: Option<String>,
    /// When this charge expires.
    pub expires_at: Option<String>,
}

impl ChargeResponse {
    /// Build a redacted display object from the original charge request.
    pub fn display_for(&self, request: &ChargeRequest) -> PaymentDisplay {
        PaymentDisplay {
            charge_id: self.charge_id.clone(),
            status: self.status,
            amount: request.amount,
            currency: request.currency,
            reference_id: request.reference_id.clone(),
            description: request.description.clone(),
