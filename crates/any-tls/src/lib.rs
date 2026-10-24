//! TLS client for any, built on vendored `BearSSL`.
#![deny(unsafe_op_in_unsafe_fn)]

use std::io::{self, Read, Write};
use std::net::TcpStream;

const CLIENT_SIZE: usize = 3720;
const X509_SIZE: usize = 3168;
const SSLIO_SIZE: usize = 40;
const IOBUF_SIZE: usize = 33178;
const DECODER_SIZE: usize = 2048;

#[repr(C, align(8))]
#[derive(Copy, Clone)]
struct BrSslClientContext {
    _storage: [u8; CLIENT_SIZE],
}

#[repr(C, align(8))]
#[derive(Copy, Clone)]
struct BrX509MinimalContext {
    _storage: [u8; X509_SIZE],
}

#[repr(C, align(8))]
#[derive(Copy, Clone)]
struct BrSslioContext {
    _storage: [u8; SSLIO_SIZE],
}

#[repr(C)]
#[derive(Copy, Clone)]
struct BrX500Name {
    data: *mut u8,
    len: usize,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct BrRsaPublicKey {
    n: *mut u8,
    nlen: usize,
    e: *mut u8,
    elen: usize,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct BrEcPublicKey {
    curve: i32,
    q: *mut u8,
    qlen: usize,
}

#[repr(C)]
#[derive(Copy, Clone)]
union BrX509PkeyKey {
    rsa: BrRsaPublicKey,
    ec: BrEcPublicKey,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct BrX509Pkey {
    key_type: u8,
    _pad: [u8; 3],
    key: BrX509PkeyKey,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct BrX509TrustAnchor {
    dn: BrX500Name,
    flags: u32,
    pkey: BrX509Pkey,
}

struct OwnedAnchor {
    dn: Vec<u8>,
    key_type: u8,
    rsa_n: Vec<u8>,
    rsa_e: Vec<u8>,
    ec_q: Vec<u8>,
    ec_curve: i32,
}

unsafe extern "C" {
    fn br_ssl_client_init_full(
        cc: *mut BrSslClientContext,
        x509: *mut BrX509MinimalContext,
        tas: *const BrX509TrustAnchor,
        tas_num: usize,
    );
    fn br_ssl_engine_set_buffer(
        cc: *mut BrSslClientContext,
        buf: *mut u8,
        buf_len: usize,
        bidi: i32,
    );
    fn br_ssl_client_reset(
        cc: *mut BrSslClientContext,
        server_name: *const u8,
        resume_session: i32,
    ) -> i32;
    fn br_sslio_init(
        ioc: *mut BrSslioContext,
        engine: *mut BrSslClientContext,
        read_func: Option<extern "C" fn(*mut core::ffi::c_void, *mut u8, usize) -> i32>,
        read_context: *mut core::ffi::c_void,
        write_func: Option<extern "C" fn(*mut core::ffi::c_void, *const u8, usize) -> i32>,
        write_context: *mut core::ffi::c_void,
    );
    fn br_sslio_read(ioc: *mut BrSslioContext, dst: *mut u8, len: usize) -> i32;
    fn br_sslio_write_all(ioc: *mut BrSslioContext, src: *const u8, len: usize) -> i32;
    fn br_sslio_flush(ioc: *mut BrSslioContext) -> i32;
    fn any_br_ssl_engine_last_error(cc: *mut BrSslClientContext) -> i32;
    fn br_x509_decoder_init(
        ctx: *mut core::ffi::c_void,
        append_dn: Option<extern "C" fn(*mut core::ffi::c_void, *const core::ffi::c_void, usize)>,
        append_dn_ctx: *mut core::ffi::c_void,
    );
    fn br_x509_decoder_push(ctx: *mut core::ffi::c_void, data: *const u8, len: usize);
    fn any_br_x509_decoder_get_pkey(ctx: *mut core::ffi::c_void) -> *mut BrX509Pkey;
    fn any_br_x509_decoder_last_error(ctx: *mut core::ffi::c_void) -> i32;
}

pub struct TlsStream {
    _tcp: Box<TcpStream>,
    client: Box<BrSslClientContext>,
    _x509: Box<BrX509MinimalContext>,
    ioc: Box<BrSslioContext>,
    _iobuf: Box<[u8; IOBUF_SIZE]>,
    _anchors_storage: Vec<OwnedAnchor>,
    _anchors_arr: Vec<BrX509TrustAnchor>,
}

impl TlsStream {
    /// # Errors
    ///
    /// Returns an error if the connection or TLS handshake fails.
    pub fn connect(host: &str, port: u16) -> io::Result<Self> {
        let tcp = TcpStream::connect((host, port))?;
        drop(tcp.set_read_timeout(Some(std::time::Duration::from_secs(30))));
        drop(tcp.set_write_timeout(Some(std::time::Duration::from_secs(30))));
        let mut tcp_box = Box::new(tcp);
        let tcp_ptr: *mut TcpStream = tcp_box.as_mut();

        let mut owned = load_system_anchors();
        let anchors = build_anchors(&mut owned);

        let mut client = Box::<BrSslClientContext>::new_uninit();
        // SAFETY: zero-init.
        // SAFETY: FFI invariants.
        unsafe {
            client.as_mut_ptr().write_bytes(0, 1);
        }
        let mut client = // SAFETY: FFI invariants.
unsafe { client.assume_init() };
        let mut x509 = Box::<BrX509MinimalContext>::new_uninit();
        // SAFETY: zero-init.
        // SAFETY: FFI invariants.
        unsafe {
            x509.as_mut_ptr().write_bytes(0, 1);
        }
        let mut x509 = // SAFETY: FFI invariants.
unsafe { x509.assume_init() };
        let mut ioc = Box::<BrSslioContext>::new_uninit();
        // SAFETY: zero-init.
        // SAFETY: FFI invariants.
        unsafe {
            ioc.as_mut_ptr().write_bytes(0, 1);
        }
        let mut ioc = // SAFETY: FFI invariants.
unsafe { ioc.assume_init() };
        let mut iobuf = Box::<[u8; IOBUF_SIZE]>::new_uninit();
        // SAFETY: zero-init.
        // SAFETY: FFI invariants.
        unsafe {
            iobuf.as_mut_ptr().write_bytes(0, 1);
        }
        let mut iobuf = // SAFETY: FFI invariants.
unsafe { iobuf.assume_init() };

        // SAFETY: FFI.
        // SAFETY: FFI invariants.
        unsafe {
            br_ssl_client_init_full(
                &raw mut *client,
                &raw mut *x509,
                anchors.as_ptr(),
                anchors.len(),
            );
            br_ssl_engine_set_buffer(&raw mut *client, iobuf.as_mut_ptr(), IOBUF_SIZE, 1);
            let name = std::ffi::CString::new(host)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "host"))?;
            br_ssl_client_reset(&raw mut *client, name.as_ptr().cast::<u8>(), 0);
            br_sslio_init(
                &raw mut *ioc,
                &raw mut *client,
                Some(sock_read),
                tcp_ptr.cast::<core::ffi::c_void>(),
                Some(sock_write),
                tcp_ptr.cast::<core::ffi::c_void>(),
            );
        }

        Ok(Self {
            _tcp: tcp_box,
            client,
            _x509: x509,
            ioc,
            _iobuf: iobuf,
            _anchors_storage: owned,
            _anchors_arr: anchors,
        })
    }
}

extern "C" fn sock_read(ctx: *mut core::ffi::c_void, buf: *mut u8, len: usize) -> i32 {
    // SAFETY: ctx is a valid TcpStream pointer.
    let tcp = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { &mut *ctx.cast::<TcpStream>() };
    let slice = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { core::slice::from_raw_parts_mut(buf, len) };
    match tcp.read(slice) {
        Ok(0) | Err(_) => -1,
        Ok(n) => i32::try_from(n).unwrap_or(-1),
    }
}

extern "C" fn sock_write(ctx: *mut core::ffi::c_void, buf: *const u8, len: usize) -> i32 {
    // SAFETY: ctx is a valid TcpStream pointer.
    let tcp = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { &mut *ctx.cast::<TcpStream>() };
    let slice = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { core::slice::from_raw_parts(buf, len) };
    match tcp.write(slice) {
        Ok(0) | Err(_) => -1,
        Ok(n) => i32::try_from(n).unwrap_or(-1),
    }
}

impl Read for TlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // SAFETY: FFI.
        let rc = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { br_sslio_read(&raw mut *self.ioc, buf.as_mut_ptr(), buf.len()) };
        if rc < 0 {
            // SAFETY: FFI.
            let err = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { any_br_ssl_engine_last_error(&raw mut *self.client) };
            if err == 0 {
                Ok(0)
            } else {
                Err(io::Error::other(format!("tls error {err}")))
            }
        } else {
            Ok(usize::try_from(rc).unwrap_or(0))
        }
    }
}

impl Write for TlsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // SAFETY: FFI.
        let rc = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { br_sslio_write_all(&raw mut *self.ioc, buf.as_ptr(), buf.len()) };
        if rc < 0 {
            // SAFETY: FFI.
            let err = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { any_br_ssl_engine_last_error(&raw mut *self.client) };
            if err == 0 {
                Ok(buf.len())
            } else {
                Err(io::Error::other(format!("tls error {err}")))
            }
        } else {
            Ok(buf.len())
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        // SAFETY: FFI.
        let rc = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { br_sslio_flush(&raw mut *self.ioc) };
        if rc < 0 {
            // SAFETY: FFI.
            let err = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { any_br_ssl_engine_last_error(&raw mut *self.client) };
            if err == 0 {
                Ok(())
            } else {
                Err(io::Error::other(format!("tls error {err}")))
            }
        } else {
            Ok(())
        }
    }
}

fn build_anchors(owned: &mut [OwnedAnchor]) -> Vec<BrX509TrustAnchor> {
    let mut anchors = Vec::with_capacity(owned.len());
    for a in owned {
        let dn_ptr = a.dn.as_mut_ptr();
        let dn_len = a.dn.len();
        let anchor = if a.key_type == 1 {
            BrX509TrustAnchor {
                dn: BrX500Name {
                    data: dn_ptr,
                    len: dn_len,
                },
                flags: 1,
                pkey: BrX509Pkey {
                    key_type: 1,
                    _pad: [0; 3],
                    key: BrX509PkeyKey {
                        rsa: BrRsaPublicKey {
                            n: a.rsa_n.as_mut_ptr(),
                            nlen: a.rsa_n.len(),
                            e: a.rsa_e.as_mut_ptr(),
                            elen: a.rsa_e.len(),
                        },
                    },
                },
            }
        } else {
            BrX509TrustAnchor {
                dn: BrX500Name {
                    data: dn_ptr,
                    len: dn_len,
                },
                flags: 1,
                pkey: BrX509Pkey {
                    key_type: 2,
                    _pad: [0; 3],
                    key: BrX509PkeyKey {
                        ec: BrEcPublicKey {
                            curve: a.ec_curve,
                            q: a.ec_q.as_mut_ptr(),
                            qlen: a.ec_q.len(),
                        },
                    },
                },
            }
        };
        anchors.push(anchor);
    }
    anchors
}

fn load_system_anchors() -> Vec<OwnedAnchor> {
    let path = std::env::var("SSL_CERT_FILE")
        .unwrap_or_else(|_| "/etc/ssl/certs/ca-certificates.crt".to_owned());
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut out = Vec::new();
    for pem in pem_certs(&text) {
        let der = base64_decode(&pem);
        if let Some(a) = decode_cert(&der) {
            out.push(a);
        }
    }
    out
}

fn pem_certs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    let begin = "-----BEGIN CERTIFICATE-----";
    let end = "-----END CERTIFICATE-----";
    while let Some(s) = rest.find(begin) {
        let after = &rest[s + begin.len()..];
        if let Some(e) = after.find(end) {
            out.push(after[..e].to_owned());
            rest = &after[e + end.len()..];
        } else {
            break;
        }
    }
    out
}

fn base64_decode(input: &str) -> Vec<u8> {
    let mut buf: Vec<u8> = Vec::new();
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || b == b'+' || b == b'/' {
            buf.push(b);
        }
    }
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < buf.len() {
        let va = dec(buf.get(i).copied().unwrap_or(b'='));
        let vb = dec(buf.get(i + 1).copied().unwrap_or(b'='));
        let vc = dec(buf.get(i + 2).copied().unwrap_or(b'='));
        let vd = dec(buf.get(i + 3).copied().unwrap_or(b'='));
        out.push((va << 2) | (vb >> 4));
        if i + 2 < buf.len() && buf[i + 2] != b'=' {
            out.push((vb << 4) | (vc >> 2));
        }
        if i + 3 < buf.len() && buf[i + 3] != b'=' {
            out.push((vc << 6) | vd);
        }
        i += 4;
    }
    out
}

const fn dec(c: u8) -> u8 {
    match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => 0,
    }
}

extern "C" fn append_dn(ctx: *mut core::ffi::c_void, buf: *const core::ffi::c_void, len: usize) {
    // SAFETY: ctx points to Vec<u8>.
    let v = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { &mut *ctx.cast::<Vec<u8>>() };
    let slice = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { core::slice::from_raw_parts(buf.cast::<u8>(), len) };
    v.extend_from_slice(slice);
}

fn decode_cert(der: &[u8]) -> Option<OwnedAnchor> {
    let mut storage = vec![0u8; DECODER_SIZE];
    let ctx = storage.as_mut_ptr().cast::<core::ffi::c_void>();
    let dn_ptr = Box::into_raw(Box::new(Vec::new()));
    // SAFETY: FFI.
    // SAFETY: FFI invariants.
    // SAFETY: FFI invariants.
    // SAFETY: FFI invariants.
    unsafe {
        br_x509_decoder_init(ctx, Some(append_dn), dn_ptr.cast::<core::ffi::c_void>());
        br_x509_decoder_push(ctx, der.as_ptr(), der.len());
    }
    // SAFETY: FFI.
    let err = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { any_br_x509_decoder_last_error(ctx) };
    if err != 0 {
        // SAFETY: FFI invariants.
        // SAFETY: FFI invariants.
        // SAFETY: FFI invariants.
        unsafe {
            drop(Box::from_raw(dn_ptr));
        }
        return None;
    }
    // SAFETY: FFI.
    let pkey_ptr = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { any_br_x509_decoder_get_pkey(ctx) };
    if pkey_ptr.is_null() {
        // SAFETY: FFI invariants.
        // SAFETY: FFI invariants.
        // SAFETY: FFI invariants.
        unsafe {
            drop(Box::from_raw(dn_ptr));
        }
        return None;
    }
    // SAFETY: pkey_ptr valid.
    let pkey = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { &*pkey_ptr };
    let dn = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { *Box::from_raw(dn_ptr) };
    let mut anchor = OwnedAnchor {
        dn,
        key_type: pkey.key_type,
        rsa_n: Vec::new(),
        rsa_e: Vec::new(),
        ec_q: Vec::new(),
        ec_curve: 0,
    };
    match pkey.key_type {
        1 => {
            // SAFETY: pkey valid.
            let rsa = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { &pkey.key.rsa };
            anchor.rsa_n = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { core::slice::from_raw_parts(rsa.n, rsa.nlen).to_vec() };
            anchor.rsa_e = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { core::slice::from_raw_parts(rsa.e, rsa.elen).to_vec() };
        }
        2 => {
            // SAFETY: pkey valid.
            let ec = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { &pkey.key.ec };
            anchor.ec_curve = ec.curve;
            anchor.ec_q = // SAFETY: FFI invariants.
// SAFETY: FFI invariants.
// SAFETY: FFI invariants.
unsafe { core::slice::from_raw_parts(ec.q, ec.qlen).to_vec() };
        }
        _ => return None,
    }
    Some(anchor)
}

pub mod https;
