//! Windows' roots, through CryptoAPI (`crypt32.dll`, `CERT_STORE_PROV_SYSTEM_W` `"ROOT"`).
//!
//! Opens the current user's logical `"ROOT"` system store read-only (which merges Current User,
//! Local Machine, Enterprise, and AuthRoot roots), enumerates every X.509 ASN.1 DER certificate
//! that is currently within its `[NotBefore, NotAfter]` validity window, and keeps each unique
//! DER within [`super::MOST_ROOTS`] and [`super::MOST_DER`].
//!
//! CryptoAPI owns each enumerated certificate context and the store handle.

#![expect(unsafe_code, reason = "enumerate and release CryptoAPI certificate contexts")]

use core::alloc::Allocator;

use windows_sys::Win32::Foundation::{
    ERROR_NO_MORE_FILES, ERROR_SUCCESS, GetLastError, SetLastError,
};
use windows_sys::Win32::Security::Cryptography::{
    CERT_CONTEXT, CERT_STORE_OPEN_EXISTING_FLAG, CERT_STORE_PROV_SYSTEM_W,
    CERT_STORE_READONLY_FLAG, CERT_SYSTEM_STORE_CURRENT_USER, CertCloseStore,
    CertEnumCertificatesInStore, CertFreeCertificateContext, CertOpenStore, CertVerifyTimeValidity,
    X509_ASN_ENCODING,
};

use super::{Looked, Place, Roots, TrustError, Why};

const STORE_NAME: &str = "Windows CryptoAPI ROOT store";

/// Reads valid X.509 root certificates from Windows' system `"ROOT"` store into `alloc`.
pub(crate) fn roots<A: Allocator + Clone>(alloc: A) -> Result<Roots<A>, TrustError> {
    let fail = |why: Why| {
        Err(TrustError { looked: [Looked { place: Place::System(STORE_NAME), why }].into() })
    };
    // SAFETY: UTF-16 NUL-terminated store name and documented system store flags.
    let handle = unsafe {
        CertOpenStore(
            CERT_STORE_PROV_SYSTEM_W,
            0,
            0,
            CERT_SYSTEM_STORE_CURRENT_USER
                | CERT_STORE_OPEN_EXISTING_FLAG
                | CERT_STORE_READONLY_FLAG,
            [b'R' as u16, b'O' as u16, b'O' as u16, b'T' as u16, 0].as_ptr().cast(),
        )
    };
    if handle.is_null() {
        return fail(Why::Status {
            call: "CertOpenStore",
            status: std::io::Error::last_os_error().raw_os_error().unwrap_or(0),
        });
    }
    struct Store(windows_sys::Win32::Security::Cryptography::HCERTSTORE);
    impl Drop for Store {
        fn drop(&mut self) {
            // SAFETY: one successful CertOpenStore handle, with no outstanding contexts.
            unsafe {
                CertCloseStore(self.0, 0);
            }
        }
    }
    let store = Store(handle);

    let mut roots = Roots::new_in(alloc);
    // One read of the store made these: the count is the value's ([`Roots::reads`]).
    roots.reads = 1;

    let mut previous: *const CERT_CONTEXT = core::ptr::null();
    loop {
        // SAFETY: thread-local last error is reset so a null cursor result is distinguishable.
        unsafe { SetLastError(ERROR_SUCCESS) };
        // SAFETY: enumeration consumes the previous context; store lives for the whole loop.
        let cert = unsafe { CertEnumCertificatesInStore(store.0, previous) };
        if cert.is_null() {
            let code = unsafe { GetLastError() };
            if code == ERROR_SUCCESS || code == ERROR_NO_MORE_FILES || code == 0x8009_2004 {
                break;
            }
            return fail(Why::Status { call: "CertEnumCertificatesInStore", status: code as i32 });
        }
        previous = cert;
        // SAFETY: the context and its CertInfo/encoded buffer remain live until the next call.
        let cert = unsafe { &*cert };
        if cert.dwCertEncodingType & X509_ASN_ENCODING == 0
            || cert.pCertInfo.is_null()
            || unsafe { CertVerifyTimeValidity(core::ptr::null(), cert.pCertInfo) } != 0
        {
            continue;
        }
        if cert.pbCertEncoded.is_null() {
            continue;
        }
        // SAFETY: CryptoAPI owns this DER buffer until the next enumeration or store close.
        let der =
            unsafe { core::slice::from_raw_parts(cert.pbCertEncoded, cert.cbCertEncoded as usize) };
        if der.is_empty() {
            continue;
        }
        if let Err(over) = roots.add(der) {
            // SAFETY: enumeration has not yet consumed this last context.
            unsafe { CertFreeCertificateContext(previous) };
            return fail(Why::Over(over));
        }
    }

    if roots.is_empty() {
        return fail(Why::NoCertificate);
    }
    Ok(roots)
}
