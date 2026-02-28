//! xdg-desktop-portal ScreenCast session management.
//!
//! Implements the D-Bus protocol for requesting screen capture access:
//! 1. CreateSession → get session handle
//! 2. SelectSources → choose monitor(s), cursor mode
//! 3. Start → user authorizes, returns PipeWire node_id
//!
//! Reference: https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.ScreenCast.html

#![cfg(feature = "pipewire")]

use std::collections::HashMap;
use tracing::{debug, info, warn};
use zbus::zvariant::{OwnedValue, Value};

/// Portal-based screen capture session.
pub struct ScreenCastPortal {
    /// D-Bus connection
    connection: zbus::Connection,
    /// Session handle (D-Bus object path)
    session_handle: Option<String>,
    /// Restore token for re-using previous authorization
    restore_token: Option<String>,
    /// PipeWire node ID for the capture stream
    node_id: Option<u32>,
}

/// Source types bitmask
#[repr(u32)]
pub enum SourceType {
    Monitor = 1,
    Window = 2,
    Virtual = 4,
}

/// Cursor mode bitmask
#[repr(u32)]
pub enum CursorMode {
    /// Cursor not included in stream
    Hidden = 1,
    /// Cursor composited into frame
    Embedded = 2,
    /// Cursor as separate metadata
    Metadata = 4,
}

/// Portal session errors.
#[derive(Debug, thiserror::Error)]
pub enum PortalError {
    #[error("D-Bus error: {0}")]
    DBus(#[from] zbus::Error),

    #[error("portal returned error response: {0}")]
    Response(u32),

    #[error("no session handle")]
    NoSession,

    #[error("user denied screen capture")]
    UserDenied,

    #[error("no streams returned")]
    NoStreams,

    #[error("missing field: {0}")]
    MissingField(String),
}

impl ScreenCastPortal {
    /// Connect to the session D-Bus and prepare for screen capture.
    pub async fn new() -> Result<Self, PortalError> {
        let connection = zbus::Connection::session().await?;
        info!("Connected to session D-Bus for portal access");
        Ok(Self {
            connection,
            session_handle: None,
            restore_token: None,
            node_id: None,
        })
    }

    /// Set a restore token from a previous session (avoids re-prompting user).
    pub fn set_restore_token(&mut self, token: String) {
        self.restore_token = Some(token);
    }

    /// Run the full portal negotiation: CreateSession → SelectSources → Start.
    /// Returns the PipeWire node_id for the capture stream.
    pub async fn negotiate(&mut self, embed_cursor: bool) -> Result<u32, PortalError> {
        self.create_session().await?;
        self.select_sources(embed_cursor).await?;
        let node_id = self.start().await?;
        self.node_id = Some(node_id);
        Ok(node_id)
    }

    /// Step 1: CreateSession
    pub async fn create_session(&mut self) -> Result<(), PortalError> {
        let session_token = format!("wlrd_{}", std::process::id());

        debug!(token = %session_token, "Creating ScreenCast session");

        // Call org.freedesktop.portal.ScreenCast.CreateSession
        let msg = self
            .connection
            .call_method(
                Some("org.freedesktop.portal.Desktop"),
                "/org/freedesktop/portal/desktop",
                Some("org.freedesktop.portal.ScreenCast"),
                "CreateSession",
                &(build_session_options(&session_token),),
            )
            .await?;

        let handle: String = msg.body().deserialize()?;
        debug!(handle = %handle, "CreateSession request dispatched");

        // Wait for Response signal
        let response = self.wait_for_response(&handle).await?;

        // Extract session_handle from response
        let session_handle = response
            .get("session_handle")
            .and_then(|v| v.downcast_ref::<zbus::zvariant::Str>().ok())
            .map(|s: zbus::zvariant::Str<'_>| s.to_string())
            .ok_or(PortalError::MissingField("session_handle".into()))?;

        info!(handle = %session_handle, "ScreenCast session created");
        self.session_handle = Some(session_handle);
        Ok(())
    }

    /// Step 2: SelectSources — request monitor capture with cursor embedding.
    pub async fn select_sources(&self, embed_cursor: bool) -> Result<(), PortalError> {
        let session = self.session_handle.as_ref().ok_or(PortalError::NoSession)?;

        let cursor_mode = if embed_cursor {
            CursorMode::Embedded as u32
        } else {
            CursorMode::Hidden as u32
        };

        let mut options: HashMap<&str, Value<'_>> = HashMap::new();
        options.insert("types", Value::U32(SourceType::Monitor as u32));
        options.insert("cursor_mode", Value::U32(cursor_mode));
        options.insert("multiple", Value::Bool(false));

        if let Some(ref token) = self.restore_token {
            options.insert("restore_token", Value::new(token.as_str()));
            // persist_mode: 2 = persist until explicitly revoked
            options.insert("persist_mode", Value::U32(2));
        }

        debug!("SelectSources: types=MONITOR, cursor={cursor_mode}");

        let msg = self
            .connection
            .call_method(
                Some("org.freedesktop.portal.Desktop"),
                "/org/freedesktop/portal/desktop",
                Some("org.freedesktop.portal.ScreenCast"),
                "SelectSources",
                &(session.as_str(), options),
            )
            .await?;

        let handle: String = msg.body().deserialize()?;
        let _response = self.wait_for_response(&handle).await?;

        info!("Sources selected successfully");
        Ok(())
    }

    /// Step 3: Start — user authorizes, returns PipeWire node_id.
    pub async fn start(&mut self) -> Result<u32, PortalError> {
        let session = self.session_handle.as_ref().ok_or(PortalError::NoSession)?;

        let options: HashMap<&str, Value<'_>> = HashMap::new();

        debug!("Starting portal session (user prompt may appear)");

        let msg = self
            .connection
            .call_method(
                Some("org.freedesktop.portal.Desktop"),
                "/org/freedesktop/portal/desktop",
                Some("org.freedesktop.portal.ScreenCast"),
                "Start",
                &(session.as_str(), "", options),
            )
            .await?;

        let handle: String = msg.body().deserialize()?;
        let response = self.wait_for_response(&handle).await?;

        // Extract streams array
        // streams is Array of (u32 node_id, Dict properties)
        let streams = response.get("streams").ok_or(PortalError::NoStreams)?;

        // Parse the first stream's node_id
        let node_id = extract_node_id(streams)?;

        // Extract restore token if available
        if let Some(token) = response.get("restore_token") {
            if let Ok(s) = token.downcast_ref::<zbus::zvariant::Str>() {
                let token_str = s.to_string();
                if !token_str.is_empty() {
                    info!("Got restore token for future sessions");
                    self.restore_token = Some(token_str);
                }
            }
        }

        info!(node_id, "Portal started, PipeWire node ready");
        Ok(node_id)
    }

    /// Get the negotiated PipeWire node ID.
    pub fn node_id(&self) -> Option<u32> {
        self.node_id
    }

    /// Get the restore token (for persisting across sessions).
    pub fn restore_token(&self) -> Option<&str> {
        self.restore_token.as_deref()
    }

    /// Wait for a portal Response signal on the given request path.
    async fn wait_for_response(
        &self,
        _request_handle: &str,
    ) -> Result<HashMap<String, OwnedValue>, PortalError> {
        // Simplified: In production, use zbus SignalStream to subscribe to
        // org.freedesktop.portal.Request::Response signal on the request_handle path.
        //
        // The response contains:
        //   response: u32 (0 = success, 1 = cancelled, 2 = other)
        //   results: a{sv} (variant dict with session_handle, streams, etc.)
        //
        // For now, return a placeholder that indicates we need the real signal
        // listener on the target machine.
        warn!(
            "Portal response waiting not fully implemented — needs real D-Bus signal subscription"
        );
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
        Ok(HashMap::new())
    }

    /// Close the session and release resources.
    pub async fn close(&mut self) -> Result<(), PortalError> {
        if let Some(ref session) = self.session_handle {
            let _ = self
                .connection
                .call_method(
                    Some("org.freedesktop.portal.Desktop"),
                    session.as_str(),
                    Some("org.freedesktop.portal.Session"),
                    "Close",
                    &(),
                )
                .await;
            info!("Portal session closed");
        }
        self.session_handle = None;
        self.node_id = None;
        Ok(())
    }
}

impl Drop for ScreenCastPortal {
    fn drop(&mut self) {
        if self.session_handle.is_some() {
            warn!("ScreenCastPortal dropped without closing — session may leak");
        }
    }
}

/// Build options dict for CreateSession.
fn build_session_options(token: &str) -> HashMap<&str, Value<'_>> {
    let mut options = HashMap::new();
    options.insert("handle_token", Value::new(token));
    options.insert("session_handle_token", Value::new(token));
    options
}

/// Extract PipeWire node_id from the streams variant.
///
/// The streams value is `a(ua{sv})` — array of (node_id, properties_dict).
/// We extract the first stream's node_id.
fn extract_node_id(streams_value: &OwnedValue) -> Result<u32, PortalError> {
    // Try to interpret as a Structure containing the node_id as first field
    // The OwnedValue for streams is complex; use TryFrom to extract
    //
    // Approach: convert to Vec of tuples via serde-like extraction
    // For robustness, try multiple downcast strategies

    // Strategy 1: Try to get the raw u32 from nested variant structure
    // In zbus v5, we can try to deserialize directly
    if let Ok(val) = <Vec<(u32, HashMap<String, OwnedValue>)>>::try_from(streams_value.clone()) {
        if let Some((node_id, _props)) = val.first() {
            return Ok(*node_id);
        }
    }

    // Strategy 2: Try Array iteration
    if let Ok(arr) = streams_value.downcast_ref::<zbus::zvariant::Array>() {
        for item in arr.iter() {
            if let Ok(structure) = item.downcast_ref::<zbus::zvariant::Structure>() {
                let fields = structure.fields();
                if let Some(first_field) = fields.first() {
                    if let Ok(node_id) = first_field.downcast_ref::<u32>() {
                        return Ok(node_id);
                    }
                }
            }
        }
    }

    Err(PortalError::NoStreams)
}
