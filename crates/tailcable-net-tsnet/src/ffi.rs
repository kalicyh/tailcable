//! Low-level safe FFI wrappers over the Go `libtsnet_bridge.a` C-ABI.
//!
//! # Memory Safety Invariants
//! - Go never passes Go heap pointers to Rust; all server and listener objects live in
//!   mutex-protected integer handle tables inside Go.
//! - Every `*mut c_char` allocated by Go (`C.CString`) is immediately wrapped in
//!   [`CGoString`] whose `Drop` unconditionally calls `tc_free_str`.
//! - Every Go export clears all output pointers on entry before any work, preventing
//!   uninitialized pointer dereferences or double frees.

use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::time::Duration;

/// Status code returned by `tc_tsnet_up` when the node reached `Running` with IPs.
pub const TC_STATUS_OK: i32 = 0;
/// Status code returned by `tc_tsnet_up` when interactive login is required.
pub const TC_STATUS_NEEDS_LOGIN: i32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum TsnetFfiError {
    #[error("FFI string parameter {field} contains an interior NUL byte")]
    InteriorNul { field: &'static str },
    #[error("tsnet FFI error: {0}")]
    GoError(String),
    #[error("tsnet Go bridge returned unexpected status code {0}")]
    UnexpectedStatus(i32),
    #[error("tsnet Go backend is disabled (compile with default feature `tsnet-go`)")]
    BackendDisabled,
}

/// Result of calling [`tsnet_up`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpOutcome {
    /// Node reached `Running` and has at least one Tailscale IP assigned.
    Running,
    /// Node requires interactive browser/headscale login at `auth_url`.
    NeedsLogin { auth_url: String },
}

/// Result of calling [`tsnet_listen_bridge`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListenBridgeResult {
    pub listener_handle: i64,
    pub actual_port: u16,
}

/// Result of calling [`tsnet_dial_bridge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialBridgeResult {
    pub local_addr: String,
    pub secret_hex: String,
}

/// Configuration parameters for [`tsnet_new`].
#[derive(Debug, Clone)]
pub struct TsnetNewParams {
    pub hostname: String,
    pub state_dir: Option<String>,
    pub auth_key: Option<String>,
    pub control_url: Option<String>,
    pub ephemeral: bool,
}

#[cfg(feature = "tsnet-go")]
mod raw {
    use std::os::raw::c_char;

    extern "C" {
        pub fn tc_tsnet_new(
            hostname: *const c_char,
            state_dir: *const c_char,
            auth_key: *const c_char,
            control_url: *const c_char,
            ephemeral: i32,
            err_out: *mut *mut c_char,
        ) -> i64;

        pub fn tc_tsnet_up(
            handle: i64,
            timeout_ms: i64,
            auth_url_out: *mut *mut c_char,
            err_out: *mut *mut c_char,
        ) -> i32;

        pub fn tc_tsnet_status_json(
            handle: i64,
            json_out: *mut *mut c_char,
            err_out: *mut *mut c_char,
        ) -> i32;

        pub fn tc_tsnet_ping_json(
            handle: i64,
            ip_str: *const c_char,
            json_out: *mut *mut c_char,
            err_out: *mut *mut c_char,
        ) -> i32;

        pub fn tc_tsnet_whois_json(
            handle: i64,
            remote_addr: *const c_char,
            json_out: *mut *mut c_char,
            err_out: *mut *mut c_char,
        ) -> i32;

        pub fn tc_tsnet_listen_bridge(
            handle: i64,
            port: u16,
            target_local_addr: *const c_char,
            secret_hex: *const c_char,
            actual_port_out: *mut u16,
            err_out: *mut *mut c_char,
        ) -> i64;

        pub fn tc_tsnet_dial_bridge(
            handle: i64,
            peer_addr: *const c_char,
            port: u16,
            timeout_ms: i64,
            local_addr_out: *mut *mut c_char,
            secret_hex_out: *mut *mut c_char,
            err_out: *mut *mut c_char,
        ) -> i32;

        pub fn tc_tsnet_listener_close(listener_handle: i64, err_out: *mut *mut c_char) -> i32;

        pub fn tc_tsnet_close(handle: i64, err_out: *mut *mut c_char) -> i32;

        pub fn tc_free_str(ptr: *mut c_char);
    }
}

/// RAII wrapper over a NUL-terminated C string allocated by Go via `C.CString`.
///
/// Guarantees `tc_free_str` is called on `Drop` across all control-flow paths.
pub(crate) struct CGoString {
    ptr: *mut c_char,
}

// Safety: `C.CString` allocates plain C-heap memory with no thread affinity.
unsafe impl Send for CGoString {}

impl CGoString {
    /// Takes ownership of a raw C string pointer returned by Go (may be null).
    ///
    /// # Safety
    /// `ptr` must either be null or a valid NUL-terminated pointer returned by
    /// Go's `C.CString` that has not already been freed.
    #[cfg_attr(not(feature = "tsnet-go"), allow(dead_code))]
    pub(crate) unsafe fn from_raw(ptr: *mut c_char) -> Self {
        Self { ptr }
    }

    #[cfg_attr(not(feature = "tsnet-go"), allow(dead_code))]
    pub(crate) fn into_option_string(self) -> Option<String> {
        if self.ptr.is_null() {
            return None;
        }
        // Safety: `self.ptr` is non-null and NUL-terminated per C.CString contract.
        let cstr = unsafe { CStr::from_ptr(self.ptr) };
        Some(cstr.to_string_lossy().into_owned())
    }
}

impl Drop for CGoString {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            #[cfg(feature = "tsnet-go")]
            // Safety: `self.ptr` was allocated by Go's C.CString and is freed once.
            unsafe {
                raw::tc_free_str(self.ptr);
            }
            self.ptr = std::ptr::null_mut();
        }
    }
}

#[cfg_attr(not(feature = "tsnet-go"), allow(dead_code))]
fn to_cstring(value: &str, field: &'static str) -> Result<CString, TsnetFfiError> {
    CString::new(value).map_err(|_| TsnetFfiError::InteriorNul { field })
}

#[cfg_attr(not(feature = "tsnet-go"), allow(dead_code))]
fn to_opt_cstring(
    value: Option<&str>,
    field: &'static str,
) -> Result<Option<CString>, TsnetFfiError> {
    match value {
        Some(s) => Ok(Some(to_cstring(s, field)?)),
        None => Ok(None),
    }
}

#[cfg_attr(not(feature = "tsnet-go"), allow(dead_code))]
fn opt_ptr(cstr: &Option<CString>) -> *const c_char {
    match cstr {
        Some(c) => c.as_ptr(),
        None => std::ptr::null(),
    }
}

/// Allocates a new embedded `tsnet.Server` inside Go and returns its integer handle.
pub fn tsnet_new(params: &TsnetNewParams) -> Result<i64, TsnetFfiError> {
    #[cfg(not(feature = "tsnet-go"))]
    {
        let _ = params;
        Err(TsnetFfiError::BackendDisabled)
    }

    #[cfg(feature = "tsnet-go")]
    {
        let c_hostname = to_cstring(&params.hostname, "hostname")?;
        let c_state_dir = to_opt_cstring(params.state_dir.as_deref(), "state_dir")?;
        let c_auth_key = to_opt_cstring(params.auth_key.as_deref(), "auth_key")?;
        let c_control_url = to_opt_cstring(params.control_url.as_deref(), "control_url")?;

        let mut err_ptr: *mut c_char = std::ptr::null_mut();
        // Safety: all input pointers are valid NUL-terminated C strings or null;
        // `err_ptr` is initialized and immediately wrapped in `CGoString`.
        let handle = unsafe {
            raw::tc_tsnet_new(
                c_hostname.as_ptr(),
                opt_ptr(&c_state_dir),
                opt_ptr(&c_auth_key),
                opt_ptr(&c_control_url),
                i32::from(params.ephemeral),
                &mut err_ptr,
            )
        };
        let err_guard = unsafe { CGoString::from_raw(err_ptr) };

        if handle <= 0 {
            return Err(TsnetFfiError::GoError(
                err_guard
                    .into_option_string()
                    .unwrap_or_else(|| "tc_tsnet_new failed without error message".to_string()),
            ));
        }
        Ok(handle)
    }
}

/// Starts the tsnet server and waits up to `timeout` for it to become `Running`
/// or emit an interactive login `AuthURL`.
pub fn tsnet_up(handle: i64, timeout: Duration) -> Result<UpOutcome, TsnetFfiError> {
    #[cfg(not(feature = "tsnet-go"))]
    {
        let _ = (handle, timeout);
        Err(TsnetFfiError::BackendDisabled)
    }

    #[cfg(feature = "tsnet-go")]
    {
        let timeout_ms = i64::try_from(timeout.as_millis()).unwrap_or(i64::MAX);
        let mut auth_url_ptr: *mut c_char = std::ptr::null_mut();
        let mut err_ptr: *mut c_char = std::ptr::null_mut();

        // Safety: out pointers are initialized and immediately wrapped in `CGoString`.
        let code = unsafe { raw::tc_tsnet_up(handle, timeout_ms, &mut auth_url_ptr, &mut err_ptr) };
        let auth_url_guard = unsafe { CGoString::from_raw(auth_url_ptr) };
        let err_guard = unsafe { CGoString::from_raw(err_ptr) };

        match code {
            TC_STATUS_OK => Ok(UpOutcome::Running),
            TC_STATUS_NEEDS_LOGIN => Ok(UpOutcome::NeedsLogin {
                auth_url: auth_url_guard.into_option_string().unwrap_or_default(),
            }),
            c if c < 0 => Err(TsnetFfiError::GoError(
                err_guard
                    .into_option_string()
                    .unwrap_or_else(|| "tc_tsnet_up failed".to_string()),
            )),
            other => Err(TsnetFfiError::UnexpectedStatus(other)),
        }
    }
}

/// Fetches the current node & peer status as raw JSON.
pub fn tsnet_status_json(handle: i64) -> Result<String, TsnetFfiError> {
    #[cfg(not(feature = "tsnet-go"))]
    {
        let _ = handle;
        Err(TsnetFfiError::BackendDisabled)
    }

    #[cfg(feature = "tsnet-go")]
    {
        let mut json_ptr: *mut c_char = std::ptr::null_mut();
        let mut err_ptr: *mut c_char = std::ptr::null_mut();

        let code = unsafe { raw::tc_tsnet_status_json(handle, &mut json_ptr, &mut err_ptr) };
        let json_guard = unsafe { CGoString::from_raw(json_ptr) };
        let err_guard = unsafe { CGoString::from_raw(err_ptr) };

        if code != TC_STATUS_OK {
            return Err(TsnetFfiError::GoError(
                err_guard
                    .into_option_string()
                    .unwrap_or_else(|| "tc_tsnet_status_json failed".to_string()),
            ));
        }
        json_guard
            .into_option_string()
            .ok_or_else(|| TsnetFfiError::GoError("empty status JSON".to_string()))
    }
}

/// Performs a Tailscale `PingDisco` to `ip` and returns raw ping JSON.
pub fn tsnet_ping_json(handle: i64, ip: &str) -> Result<String, TsnetFfiError> {
    #[cfg(not(feature = "tsnet-go"))]
    {
        let _ = (handle, ip);
        Err(TsnetFfiError::BackendDisabled)
    }

    #[cfg(feature = "tsnet-go")]
    {
        let c_ip = to_cstring(ip, "ip_str")?;
        let mut json_ptr: *mut c_char = std::ptr::null_mut();
        let mut err_ptr: *mut c_char = std::ptr::null_mut();

        let code =
            unsafe { raw::tc_tsnet_ping_json(handle, c_ip.as_ptr(), &mut json_ptr, &mut err_ptr) };
        let json_guard = unsafe { CGoString::from_raw(json_ptr) };
        let err_guard = unsafe { CGoString::from_raw(err_ptr) };

        if code != TC_STATUS_OK {
            return Err(TsnetFfiError::GoError(
                err_guard
                    .into_option_string()
                    .unwrap_or_else(|| "tc_tsnet_ping_json failed".to_string()),
            ));
        }
        json_guard
            .into_option_string()
            .ok_or_else(|| TsnetFfiError::GoError("empty ping JSON".to_string()))
    }
}

/// Performs Tailscale `WhoIs` for `remote_addr` (`ip:port` or `ip`) and returns raw JSON.
pub fn tsnet_whois_json(handle: i64, remote_addr: &str) -> Result<String, TsnetFfiError> {
    #[cfg(not(feature = "tsnet-go"))]
    {
        let _ = (handle, remote_addr);
        Err(TsnetFfiError::BackendDisabled)
    }

    #[cfg(feature = "tsnet-go")]
    {
        let c_addr = to_cstring(remote_addr, "remote_addr")?;
        let mut json_ptr: *mut c_char = std::ptr::null_mut();
        let mut err_ptr: *mut c_char = std::ptr::null_mut();

        let code = unsafe {
            raw::tc_tsnet_whois_json(handle, c_addr.as_ptr(), &mut json_ptr, &mut err_ptr)
        };
        let json_guard = unsafe { CGoString::from_raw(json_ptr) };
        let err_guard = unsafe { CGoString::from_raw(err_ptr) };

        if code != TC_STATUS_OK {
            return Err(TsnetFfiError::GoError(
                err_guard
                    .into_option_string()
                    .unwrap_or_else(|| "tc_tsnet_whois_json failed".to_string()),
            ));
        }
        json_guard
            .into_option_string()
            .ok_or_else(|| TsnetFfiError::GoError("empty whois JSON".to_string()))
    }
}

/// Starts a tsnet TCP listener on `:port` forwarding accepted Tailnet streams to
/// Rust's loopback listener at `target_local_addr` with the 32-byte `secret_hex`.
pub fn tsnet_listen_bridge(
    handle: i64,
    port: u16,
    target_local_addr: &str,
    secret_hex: &str,
) -> Result<ListenBridgeResult, TsnetFfiError> {
    #[cfg(not(feature = "tsnet-go"))]
    {
        let _ = (handle, port, target_local_addr, secret_hex);
        Err(TsnetFfiError::BackendDisabled)
    }

    #[cfg(feature = "tsnet-go")]
    {
        let c_target = to_cstring(target_local_addr, "target_local_addr")?;
        let c_secret = to_cstring(secret_hex, "secret_hex")?;
        let mut actual_port: u16 = 0;
        let mut err_ptr: *mut c_char = std::ptr::null_mut();

        let listener_handle = unsafe {
            raw::tc_tsnet_listen_bridge(
                handle,
                port,
                c_target.as_ptr(),
                c_secret.as_ptr(),
                &mut actual_port,
                &mut err_ptr,
            )
        };
        let err_guard = unsafe { CGoString::from_raw(err_ptr) };

        if listener_handle <= 0 {
            return Err(TsnetFfiError::GoError(
                err_guard
                    .into_option_string()
                    .unwrap_or_else(|| "tc_tsnet_listen_bridge failed".to_string()),
            ));
        }
        Ok(ListenBridgeResult {
            listener_handle,
            actual_port,
        })
    }
}

/// Dials `peer_addr:port` over tsnet and opens a one-shot secret-authenticated
/// loopback bridge returning `(local_addr, secret_hex)`.
pub fn tsnet_dial_bridge(
    handle: i64,
    peer_addr: &str,
    port: u16,
    timeout: Duration,
) -> Result<DialBridgeResult, TsnetFfiError> {
    #[cfg(not(feature = "tsnet-go"))]
    {
        let _ = (handle, peer_addr, port, timeout);
        Err(TsnetFfiError::BackendDisabled)
    }

    #[cfg(feature = "tsnet-go")]
    {
        let c_peer = to_cstring(peer_addr, "peer_addr")?;
        let timeout_ms = i64::try_from(timeout.as_millis()).unwrap_or(i64::MAX);
        let mut local_addr_ptr: *mut c_char = std::ptr::null_mut();
        let mut secret_hex_ptr: *mut c_char = std::ptr::null_mut();
        let mut err_ptr: *mut c_char = std::ptr::null_mut();

        let code = unsafe {
            raw::tc_tsnet_dial_bridge(
                handle,
                c_peer.as_ptr(),
                port,
                timeout_ms,
                &mut local_addr_ptr,
                &mut secret_hex_ptr,
                &mut err_ptr,
            )
        };
        let local_addr_guard = unsafe { CGoString::from_raw(local_addr_ptr) };
        let secret_hex_guard = unsafe { CGoString::from_raw(secret_hex_ptr) };
        let err_guard = unsafe { CGoString::from_raw(err_ptr) };

        if code != TC_STATUS_OK {
            return Err(TsnetFfiError::GoError(
                err_guard
                    .into_option_string()
                    .unwrap_or_else(|| "tc_tsnet_dial_bridge failed".to_string()),
            ));
        }
        let local_addr = local_addr_guard
            .into_option_string()
            .ok_or_else(|| TsnetFfiError::GoError("missing local_addr_out".to_string()))?;
        let secret_hex = secret_hex_guard
            .into_option_string()
            .ok_or_else(|| TsnetFfiError::GoError("missing secret_hex_out".to_string()))?;

        Ok(DialBridgeResult {
            local_addr,
            secret_hex,
        })
    }
}

/// Closes a previously opened tsnet listener handle.
pub fn tsnet_listener_close(listener_handle: i64) -> Result<(), TsnetFfiError> {
    #[cfg(not(feature = "tsnet-go"))]
    {
        let _ = listener_handle;
        Err(TsnetFfiError::BackendDisabled)
    }

    #[cfg(feature = "tsnet-go")]
    {
        let mut err_ptr: *mut c_char = std::ptr::null_mut();
        let code = unsafe { raw::tc_tsnet_listener_close(listener_handle, &mut err_ptr) };
        let err_guard = unsafe { CGoString::from_raw(err_ptr) };

        if code != TC_STATUS_OK {
            return Err(TsnetFfiError::GoError(
                err_guard
                    .into_option_string()
                    .unwrap_or_else(|| "tc_tsnet_listener_close failed".to_string()),
            ));
        }
        Ok(())
    }
}

/// Closes a previously opened tsnet server handle and all listeners owned by it.
pub fn tsnet_close(handle: i64) -> Result<(), TsnetFfiError> {
    #[cfg(not(feature = "tsnet-go"))]
    {
        let _ = handle;
        Err(TsnetFfiError::BackendDisabled)
    }

    #[cfg(feature = "tsnet-go")]
    {
        let mut err_ptr: *mut c_char = std::ptr::null_mut();
        let code = unsafe { raw::tc_tsnet_close(handle, &mut err_ptr) };
        let err_guard = unsafe { CGoString::from_raw(err_ptr) };

        if code != TC_STATUS_OK {
            return Err(TsnetFfiError::GoError(
                err_guard
                    .into_option_string()
                    .unwrap_or_else(|| "tc_tsnet_close failed".to_string()),
            ));
        }
        Ok(())
    }
}
