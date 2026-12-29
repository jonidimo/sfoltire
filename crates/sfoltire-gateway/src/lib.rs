//! `sfoltire-gateway` — Context Gateway & Episodic Memory daemon.
//!
//! Layering:
//!
//! ```text
//! main → service ──┬── db::{store,search,truth}   (PostgreSQL)
//!                  ├── embed                       (CPU embeddings :8082)
//!                  ├── proxy                       (axum :8083 → TabbyAPI :8080)
//!                  └── indexer                     (tree-sitter → memory_blocks + code_edges)
//!          mcp_server (rmcp stdio) ──┘
//! ```
//!
//! Pure domain logic (ReFold, DeLoop, canonicalisation, adapters, PageRank,
//! RRF) lives in `sfoltire-core` and is fully unit-tested without a database.

pub mod activity;
pub mod bench;
pub mod chunking;
pub mod config;
pub mod count_semantic;
pub mod csls;
pub mod db;
pub mod embed;
pub mod embedder_manager;
pub mod error;
pub mod indexer;
pub mod integrate;
pub mod mcp_server;
pub mod media;
pub mod onboarding;
pub mod proxy;
pub mod service;
pub mod settings;
pub mod treesitter;
pub mod upstreams;
pub mod watch;
pub mod web;

pub use config::Config;
pub use error::GatewayError;
pub use service::Gateway;
