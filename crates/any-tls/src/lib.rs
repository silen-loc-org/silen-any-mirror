//! TLS client for any, built on vendored `BearSSL`. The only crate that calls `BearSSL`.
//!
//! Only the client side is used. The trust store is the system CA bundle, read at runtime.
#![deny(unsafe_op_in_unsafe_fn)]

// FFI bindings for BearSSL are added here as needed.
