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

