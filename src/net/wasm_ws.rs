//! Native browser `WebSocket` packet transport for `wasm32-unknown-unknown`.
//!
//! Carries the exact same binary [`super::wire::PacketFrame`] datagrams as
//! [`super::ws_bridge::WsHostBridge`] so Browser WASM clients can join a
//! Desktop Host (`wss://...ts.net/broforce` or local `ws://127.0.0.1:7778`)
//! with zero UDP sockets, zero threads, and zero `unsafe` code.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU32, Ordering};

use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{BinaryType, CloseEvent, ErrorEvent, MessageEvent, WebSocket};

use super::ws_bridge::parse_ws_url;

const MAX_RX_QUEUE: usize = 2048;
const MAX_TX_QUEUE: usize = 64;

static NEXT_WS_ID: AtomicU32 = AtomicU32::new(1);

struct WasmWsSlot {
    ws: WebSocket,
    open: bool,
    closed: bool,
    disconnect_reported: bool,
    error: Option<String>,
    rx_queue: VecDeque<Vec<u8>>,
    tx_queue: VecDeque<Vec<u8>>,
    _on_open: Closure<dyn FnMut()>,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_error: Closure<dyn FnMut(ErrorEvent)>,
    _on_close: Closure<dyn FnMut(CloseEvent)>,
}

thread_local! {
    static WS_SLOTS: RefCell<HashMap<u32, WasmWsSlot>> = RefCell::new(HashMap::new());
}

/// `Send + Sync` handle to a browser `web_sys::WebSocket` stored in the
/// single-threaded WASM thread-local registry.
pub(crate) struct WasmWsClient {
    id: u32,
    peer_addr: SocketAddr,
}

impl WasmWsClient {
    /// Opens a binary browser `WebSocket` connection to `url` (`wss://` / `ws://` /
    /// `https://` / `http://`).
    pub(crate) fn connect(url: &str) -> Result<Self, String> {
        let parsed = parse_ws_url(url)?;
        if !parsed.tls {
            let host_lower = parsed.host.to_ascii_lowercase();
            let is_local =
                host_lower == "localhost" || host_lower == "127.0.0.1" || host_lower == "::1";
            let page_is_https = web_sys::window()
                .and_then(|w| w.location().protocol().ok())
                .is_some_and(|p| p.eq_ignore_ascii_case("https:"));
            if page_is_https && !is_local {
                return Err("HTTPS PAGE REQUIRES WSS:// URL".to_string());
            }
        }
        let canonical = parsed.to_ws_url();
        let ws = WebSocket::new(&canonical).map_err(|e| {
            let msg = e.as_string().unwrap_or_else(|| format!("{e:?}"));
            format!("WEBSOCKET INIT FAILED: {msg}")
        })?;
        ws.set_binary_type(BinaryType::Arraybuffer);

        let id = NEXT_WS_ID.fetch_add(1, Ordering::Relaxed).max(1);
        let port = ((id % 60_000) as u16).max(1);
        let peer_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

        let on_open = Closure::<dyn FnMut()>::new(move || {
            WS_SLOTS.with(|slots| {
                let mut map = slots.borrow_mut();
                if let Some(slot) = map.get_mut(&id) {
                    slot.open = true;
                    while let Some(pkt) = slot.tx_queue.pop_front() {
                        let _ = slot.ws.send_with_u8_array(&pkt);
                    }
                }
            });
        });

        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |ev: MessageEvent| {
            let Ok(ab) = ev.data().dyn_into::<js_sys::ArrayBuffer>() else {
                return;
            };
            let bytes = js_sys::Uint8Array::new(&ab).to_vec();
            if bytes.is_empty() {
                return;
            }
            WS_SLOTS.with(|slots| {
                let mut map = slots.borrow_mut();
                if let Some(slot) = map.get_mut(&id) {
                    if slot.rx_queue.len() >= MAX_RX_QUEUE {
                        slot.rx_queue.pop_front();
                    }
                    slot.rx_queue.push_back(bytes);
                }
            });
        });

        let on_error = Closure::<dyn FnMut(ErrorEvent)>::new(move |_ev: ErrorEvent| {
            WS_SLOTS.with(|slots| {
                let mut map = slots.borrow_mut();
                if let Some(slot) = map.get_mut(&id)
                    && slot.error.is_none()
                {
                    slot.error = Some("WEBSOCKET CONNECTION FAILED".to_string());
                }
            });
        });

        let on_close = Closure::<dyn FnMut(CloseEvent)>::new(move |ev: CloseEvent| {
            WS_SLOTS.with(|slots| {
                let mut map = slots.borrow_mut();
                if let Some(slot) = map.get_mut(&id) {
                    slot.closed = true;
                    if slot.error.is_none() {
                        let code = ev.code();
                        slot.error = Some(if !slot.open {
                            format!("WS CONNECT FAILED (CODE {code})")
                        } else if code == 1000 {
                            "disconnected".to_string()
                        } else {
                            format!("WS CLOSED (CODE {code})")
                        });
                    }
                }
            });
        });

        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        ws.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));

        WS_SLOTS.with(|slots| {
            slots.borrow_mut().insert(
                id,
                WasmWsSlot {
                    ws,
                    open: false,
                    closed: false,
                    disconnect_reported: false,
                    error: None,
                    rx_queue: VecDeque::new(),
                    tx_queue: VecDeque::new(),
                    _on_open: on_open,
                    _on_message: on_message,
                    _on_error: on_error,
                    _on_close: on_close,
                },
            );
        });

        Ok(Self { id, peer_addr })
    }

    pub(crate) fn peer_addr(&self) -> SocketAddr {
        self.peer_addr
    }

    pub(crate) fn is_open(&self) -> bool {
        WS_SLOTS.with(|slots| slots.borrow().get(&self.id).is_some_and(|s| s.open))
    }

    pub(crate) fn send(&self, data: &[u8]) {
        WS_SLOTS.with(|slots| {
            let mut map = slots.borrow_mut();
            let Some(slot) = map.get_mut(&self.id) else {
                return;
            };
            if slot.closed {
                return;
            }
            if slot.open {
                let _ = slot.ws.send_with_u8_array(data);
            } else if slot.tx_queue.len() < MAX_TX_QUEUE {
                slot.tx_queue.push_back(data.to_vec());
            }
        });
    }

    pub(crate) fn try_recv(&self) -> Option<Vec<u8>> {
        WS_SLOTS.with(|slots| {
            slots
                .borrow_mut()
                .get_mut(&self.id)
                .and_then(|s| s.rx_queue.pop_front())
        })
    }

    pub(crate) fn take_closed_reason(&self) -> Option<String> {
        WS_SLOTS.with(|slots| {
            let mut map = slots.borrow_mut();
            let slot = map.get_mut(&self.id)?;
            if slot.closed && !slot.disconnect_reported {
                slot.disconnect_reported = true;
                Some(
                    slot.error
                        .take()
                        .unwrap_or_else(|| "disconnected".to_string()),
                )
            } else {
                None
            }
        })
    }
}

impl Drop for WasmWsClient {
    fn drop(&mut self) {
        WS_SLOTS.with(|slots| {
            if let Some(slot) = slots.borrow_mut().remove(&self.id) {
                slot.ws.set_onopen(None);
                slot.ws.set_onmessage(None);
                slot.ws.set_onerror(None);
                slot.ws.set_onclose(None);
                let _ = slot.ws.close();
            }
        });
    }
}
