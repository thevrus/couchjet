//! PlayStation Remote Play protocol.
//!
//! The files sit in folders by what changes together — `console/` (the console: model,
//! discovery, pairing), `control/` (session control), `media/` (the media stream),
//! `keys/` (session keys), `pad/` (controller, its feedback, the mic) — while the module
//! tree stays flat, so every path below is the one callers use.

#[path = "console/discovery.rs"]
pub mod discovery;
#[path = "console/regist.rs"]
pub mod regist;
#[path = "console/target.rs"]
pub mod target;

#[path = "control/session.rs"]
pub mod session;
#[path = "control/http.rs"]
mod http;
#[path = "control/ctrl.rs"]
pub mod ctrl;
#[path = "control/rudp.rs"]
pub mod rudp;

#[path = "keys/rpcrypt.rs"]
pub mod rpcrypt;
#[path = "keys/rpcrypt_tables.rs"]
mod rpcrypt_tables;
#[path = "keys/gkcrypt.rs"]
pub mod gkcrypt;
#[path = "keys/ecdh.rs"]
pub mod ecdh;

#[path = "media/stream.rs"]
pub mod stream;
#[path = "media/proto.rs"]
pub mod proto;
#[path = "media/packet.rs"]
pub mod packet;
#[path = "media/takion.rs"]
pub mod takion;
#[path = "media/av.rs"]
pub mod av;
#[path = "media/fec.rs"]
pub mod fec;
#[path = "media/frame.rs"]
pub mod frame;
#[path = "media/hevc.rs"]
pub mod hevc;
#[path = "media/senkusha.rs"]
pub mod senkusha;

#[path = "pad/feedback.rs"]
pub mod feedback;
#[path = "pad/mic.rs"]
pub mod mic;
#[path = "pad/controller.rs"]
pub mod controller;
