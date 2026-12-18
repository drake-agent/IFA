//! ifa: read and operate a real iPhone from an agent.
//!
//! Layers, top to bottom. A module uses the layers below its own and, with
//! no cycle, modules of its own layer; never one above (`tests/layers.rs`
//! checks both):
//! surfaces (main, cli, client, daemon, mcp, script, batch, human,
//! viewer) →
//! commands (registry: the command table and dispatch) →
//! handlers (actions, typing, dnd, listread, doctor, diagnose, devices,
//! connect, scripts, ready) → context (ctx: what a daemon holds for its phone) →
//! streams (syslog, record, view) → device (device: the session, the input gate
//! and the phones; video, ddi) → reading (ax, selector, geometry, guard,
//! rules, keys) → model (display, gesture, link, tree) → transport (usbmux, route,
//! addr, wireless) → base (reply, codes, config, env, log, paths, i18n,
//! clock, events, build).

// `Fail` carries its extra fields inline; every command returns it, so the
// size lint would fire on all of them.
#![allow(clippy::result_large_err)]

// base
pub mod build;
pub mod clock;
pub mod codes;
pub mod config;
pub mod env;
pub mod events;
pub mod i18n;
pub mod log;
pub mod paths;
pub mod reply;

// transport
pub mod addr;
pub mod route;
pub mod usbmux;
pub mod wireless;

// model: shared phone types
pub mod model;

// reading
pub mod ax;
pub mod geometry;
pub mod guard;
pub mod keys;
pub mod rules;
pub mod selector;

// device
pub mod ddi;
pub mod device;
pub mod video;

// streams
pub mod record;
pub mod syslog;
pub mod view;

// context
pub mod ctx;

// handlers
pub mod actions;
pub mod connect;
pub mod devices;
pub mod diagnose;
pub mod dnd;
pub mod doctor;
pub mod listread;
pub mod ready;
pub mod scripts;
pub mod typing;

// commands
pub mod registry;

// surfaces
pub mod batch;
pub mod cli;
pub mod client;
pub mod daemon;
pub mod human;
pub mod mcp;
pub mod script;
pub mod viewer;
