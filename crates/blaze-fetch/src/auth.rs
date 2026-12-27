//! Sans-IO Cargo registry credential resolution and secret redaction (issue #315).
//!
//! Resolves credentials for private and `auth-required` sparse registries without any ambient
//! environment, filesystem, or process access (rules 14 and 75):
//!
//! 1. `CARGO_REGISTRIES_<UPPER_UNDERSCORE_NAME>_TOKEN` (and `CARGO_REGISTRY_TOKEN` for default
//!    `crates-io`), read through an explicit [`EnvLookup`] capability;
//! 2. `$CARGO_HOME/credentials.toml` (and legacy `$CARGO_HOME/credentials`)
//!    `[registries.<name>] token = "..."` (or `[registry] token = "..."` for `crates-io`), parsed
//!    with bounded `toml_edit` parsing;
//! 3. Explicit `cargo:token-from-stdout <cmd> [args...]` and external Cargo credential-process v1
//!    providers via an explicit [`CredentialProcess`] capability (bounded timeout, non-zero exit
//!    refused loudly);
//! 4. Unported OS keychain providers (`cargo:macos-keychain`, `cargo:libsecret`, `cargo:wincred`)
//!    are refused loudly by name with an actionable error pointing to
//!    `CARGO_REGISTRIES_<NAME>_TOKEN` or `$CARGO_HOME/credentials.toml` (rule 3: no fallback).
//!
//! **Secret redaction:** [`AuthToken`] ALWAYS prints `<redacted>` in `Debug` and
//! `Display`, zeroes its bytes on drop, and is never included in store keys,
//! cache paths, or error messages.

// #![blaze::sans_io]
#![forbid(unsafe_code)]

use alloc::alloc::Global;
use alloc::string::{String, ToString};
use alloc::{string::String as CapString, vec::Vec as CapVec};
use arrayvec::ArrayString;
use arrayvec::CapacityError;
use core::fmt::Write as _;

/// HTTP header name carrying registry credentials (`Authorization`).
pub const AUTHORIZATION_HEADER: &str = "authorization";

/// Cargo's canonical name for the default `crates.io` registry.
pub const DEFAULT_REGISTRY_NAME: &str = "crates-io";

/// Maximum length of a single registry token in bytes (rule 18).
pub const MAX_TOKEN_BYTES: usize = 16 * 1024;

/// Maximum byte length of a Cargo `credentials.toml` or `config.toml` file (rule 18).
pub const MAX_CREDENTIALS_BYTES: usize = 1 << 20;

/// Maximum byte length accepted from an external credential provider's stdout (rule 18).
pub const MAX_PROCESS_OUTPUT_BYTES: usize = 64 * 1024;

/// Default bounded timeout for external credential processes, in milliseconds (rule 18).
pub const DEFAULT_PROCESS_TIMEOUT_MS: u64 = 30_000;

/// Maximum stderr bytes retained for diagnostics when an external provider fails (rule 18).
pub const MAX_STDERR_SNIPPET_BYTES: usize = 512;

/// Maximum argument count accepted in a `credential-provider` array (rule 18).
pub const MAX_PROVIDER_ARGS: usize = 64;

/// Built-in provider name for Cargo's plain-token provider (`CARGO_REGISTRIES_*_TOKEN` /
/// `credentials.toml`).
pub const PROVIDER_TOKEN: &str = "cargo:token";

/// Built-in provider name for `cargo:token-from-stdout`.
pub const PROVIDER_TOKEN_FROM_STDOUT: &str = "cargo:token-from-stdout";

/// Unported OS keychain provider on macOS.
pub const PROVIDER_MACOS_KEYCHAIN: &str = "cargo:macos-keychain";

/// Unported OS keychain provider on Linux.
pub const PROVIDER_LIBSECRET: &str = "cargo:libsecret";

/// Unported OS keychain provider on Windows.
pub const PROVIDER_WINCRED: &str = "cargo:wincred";

/// Unported asymmetric token provider.
pub const PROVIDER_PASETO: &str = "cargo:paseto";

/// Maximum nesting depth allowed in TOML arrays/inline tables (rule 18).
const MAX_TOML_DEPTH: usize = 16;

const PROCESS_JSON_DEPTH: usize = 16;
const PROCESS_JSON_NUMBER_LEN: usize = 40;

/// Redacted secret registry authentication token.
///
/// `Debug` and `Display` ALWAYS print `<redacted>` and never expose token bytes.
/// Bytes are scrubbed in memory when dropped.
pub struct AuthToken {
    text: ArrayString<MAX_TOKEN_BYTES>,
}

/// Why a raw token string was refused before becoming an [`AuthToken`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TokenRefused {
    /// The token was empty (or whitespace-only after stdout trimming).
    Empty,
    /// The token exceeded [`MAX_TOKEN_BYTES`].
    TooLong { len: usize, most: usize },
    /// The token contained an ASCII control character (such as `\r`, `\n`, or `\0`), which could
    /// inject HTTP headers.
    ControlChar,
}

impl core::fmt::Display for TokenRefused {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            TokenRefused::Empty => write!(out, "{}", "token is empty")?,
            TokenRefused::TooLong { len, most } => {
                write!(out, "{}{}{}{}", "token is ", len, " bytes, past the limit of ", most)?
            }
            TokenRefused::ControlChar => write!(
                out,
                "{}",
                "token contains an ASCII control character (such as CR, LF, or NUL)"
            )?,
        };
        Ok(())
    }
}

impl AuthToken {
    /// Validates `raw` and stores it as a redacted [`AuthToken`].
    ///
    /// Refuses empty tokens, tokens past [`MAX_TOKEN_BYTES`], and tokens containing ASCII control
    /// characters (`< 0x20` or `0x7f`) to prevent HTTP header injection by construction (rule 73).
    pub fn new(raw: &str) -> Result<AuthToken, TokenRefused> {
        if raw.is_empty() {
            return Err(TokenRefused::Empty);
        }
        if raw.len() > MAX_TOKEN_BYTES {
            return Err(TokenRefused::TooLong { len: raw.len(), most: MAX_TOKEN_BYTES });
        }
        if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(TokenRefused::ControlChar);
        }
        let mut text = ArrayString::<MAX_TOKEN_BYTES>::new();
        if text.try_push_str(raw).is_err() {
            return Err(TokenRefused::TooLong { len: raw.len(), most: MAX_TOKEN_BYTES });
        }
        Ok(AuthToken { text })
    }

    /// Validates `raw` and stores it as a redacted [`AuthToken`].
    pub fn new_in(raw: &str, _alloc: Global) -> Result<AuthToken, TokenRefused> {
        Self::new(raw)
    }

    /// Clones this token.
    pub fn clone_in(&self, _alloc: Global) -> AuthToken {
        AuthToken { text: self.text }
    }

    /// Explicit wire-boundary accessor returning the `Authorization` header value verbatim as
    /// Cargo writes it. Callers MUST NOT log, format into errors, or hash this value into keys.
    #[inline]
    pub fn as_header_value(&self) -> &str {
        self.text.as_str()
    }

    /// Byte length of the token (metadata only; never reveals bytes).
    #[inline]
    pub fn len(&self) -> usize {
        self.text.len()
    }

    /// Always `false` for any constructed [`AuthToken`] (non-empty by construction).
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
}

impl Clone for AuthToken {
    fn clone(&self) -> AuthToken {
        AuthToken { text: self.text }
    }
}

impl Drop for AuthToken {
    fn drop(&mut self) {
        const ZEROS: &str = "\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        let mut rem = self.text.len();
        self.text.clear();
        while rem > 0 {
            let chunk = rem.min(ZEROS.len());
            let Some(slice) = ZEROS.get(..chunk) else { break };
            if self.text.try_push_str(slice).is_err() {
                break;
            }
            rem -= chunk;
        }
        self.text.clear();
        core::hint::black_box(&self.text);
    }
}

impl PartialEq for AuthToken {
    fn eq(&self, other: &Self) -> bool {
        let a = self.text.as_bytes();
        let b = other.text.as_bytes();
        if a.len() != b.len() {
            return false;
        }
        let mut diff = 0u8;
        for (&x, &y) in a.iter().zip(b.iter()) {
            diff |= x ^ y;
        }
        diff == 0
    }
}

impl Eq for AuthToken {}

impl core::fmt::Display for AuthToken {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(out, "{}", "<redacted>")?;
        Ok(())
    }
}

/// Which credential source provided an [`AuthToken`], safe for logs and 401 diagnostics.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CredentialSource {
    /// Environment variable (`CARGO_REGISTRIES_<NAME>_TOKEN` or `CARGO_REGISTRY_TOKEN`).
    EnvVar { name: ArrayString<128> },
    /// `$CARGO_HOME/credentials.toml`.
    CredentialsToml,
    /// Legacy `$CARGO_HOME/credentials`.
    LegacyCredentials,
    /// `cargo:token-from-stdout <program>`.
    TokenFromStdout { program: ArrayString<256> },
    /// External Cargo credential-process v1 provider.
    CredentialProcess { program: ArrayString<256> },
}

impl CredentialSource {
    pub fn env_var(name: &str) -> CredentialSource {
        CredentialSource::EnvVar { name: fixed_truncate(name) }
    }

    pub fn token_from_stdout(program: &str) -> CredentialSource {
        CredentialSource::TokenFromStdout { program: fixed_truncate(program) }
    }

    pub fn credential_process(program: &str) -> CredentialSource {
        CredentialSource::CredentialProcess { program: fixed_truncate(program) }
    }
}

impl core::fmt::Display for CredentialSource {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            CredentialSource::EnvVar { name } => {
                write!(out, "{}{}{}", "environment variable `", name.as_str(), "`")?
            }
            CredentialSource::CredentialsToml => {
                write!(out, "{}", "`$CARGO_HOME/credentials.toml`")?
            }
            CredentialSource::LegacyCredentials => write!(out, "{}", "`$CARGO_HOME/credentials`")?,
            CredentialSource::TokenFromStdout { program } => write!(
                out,
                "{}{}{}",
                "`cargo:token-from-stdout` provider `",
                program.as_str(),
                "`"
            )?,
            CredentialSource::CredentialProcess { program } => {
                write!(out, "{}{}{}", "credential-process provider `", program.as_str(), "`")?
            }
        };
        Ok(())
    }
}

/// A resolved registry credential: its registry name, redacted token, and human-readable source.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedCredential {
    pub registry: ArrayString<128>,
    pub token: AuthToken,
    pub source: CredentialSource,
}

/// Structured, zero-heap, secret-free diagnostic attached to a `401 Unauthorized` response.
///
/// Names the registry and which credential source was sent (or which sources were checked when no
/// credentials were configured), and by construction can never carry token bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct UnauthorizedInfo {
    /// Registry name or index URL.
    pub registry: ArrayString<128>,
    /// Credential source sent, or sources checked when no token was configured.
    pub source: ArrayString<192>,
    /// Whether an `Authorization` header was actually sent on the rejected request.
    pub token_sent: bool,
}

impl UnauthorizedInfo {
    /// Builds an [`UnauthorizedInfo`], truncating long names on a UTF-8 character boundary so
    /// constructing an error can never panic (rule 20).
    pub fn new(registry: &str, source: &str, token_sent: bool) -> UnauthorizedInfo {
        UnauthorizedInfo {
            registry: fixed_truncate::<128>(registry),
            source: fixed_truncate::<192>(source),
            token_sent,
        }
    }

    pub fn registry_str(&self) -> &str {
        self.registry.as_str()
    }

    pub fn source_str(&self) -> &str {
        self.source.as_str()
    }
}

impl core::fmt::Display for UnauthorizedInfo {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let registry = self.registry_str();
        let source = self.source_str();
        write!(out, "{}{}{}", "401 Unauthorized from registry `", registry, "`: ")?;
        if self.token_sent {
            write!(
                out,
                "{}{}{}",
                "credentials from ",
                source,
                " were rejected (verify that the token is valid and has read access)"
            )?;
        } else {
            write!(
                out,
                "{}{}{}",
                "authentication required, no credentials found (checked ", source, ")"
            )?;
        };
        Ok(())
    }
}

pub(crate) fn fixed_truncate<const N: usize>(text: &str) -> ArrayString<N> {
    let mut out = ArrayString::<N>::new();
    let mut end = text.len().min(N);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    if let Some(slice) = text.get(..end) {
        _ = out.try_push_str(slice);
    }
    out
}

/// Why reading an explicit environment variable failed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EnvReadError {
    /// The variable name was not a valid environment variable identifier.
    InvalidName,
    /// The narrowed `Env` capability denied reading this variable (never treated as unset).
    NotAllowed,
}

impl core::fmt::Display for EnvReadError {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            EnvReadError::InvalidName => {
                write!(out, "{}", "is not a valid environment variable name")?
            }
            EnvReadError::NotAllowed => {
                write!(out, "{}", "is not allowed by the command's environment grant")?
            }
        };
        Ok(())
    }
}

/// Explicit environment-variable reader capability (rule 75: zero ambient `std::env::var`).
pub trait EnvLookup {
    fn get(&self, name: &str) -> Result<Option<&str>, EnvReadError>;
}

/// Empty environment lookup: every variable is unset.
#[derive(Clone, Copy, Default)]
pub struct NoEnv;

impl EnvLookup for NoEnv {
    fn get(&self, _name: &str) -> Result<Option<&str>, EnvReadError> {
        Ok(None)
    }
}

impl EnvLookup for &[(&str, &str)] {
    fn get(&self, name: &str) -> Result<Option<&str>, EnvReadError> {
        Ok(self.iter().rev().find(|(k, _)| *k == name).map(|(_, v)| *v))
    }
}

/// Output returned by an external credential provider process.
///
/// [`DebugForm`] redacts `stdout` so tokens written by `cargo:token-from-stdout` or
/// credential-process helpers are never exposed in logs or assertion messages.
pub struct ProcessOutput {
    pub exit_code: i32,
    pub stdout: CapVec<u8>,
    pub stderr: ArrayString<MAX_STDERR_SNIPPET_BYTES>,
}

impl Drop for ProcessOutput {
    fn drop(&mut self) {
        self.stdout.as_mut_slice().fill(0);
        core::hint::black_box(self.stdout.as_slice());
    }
}

/// Why invoking an external credential provider failed at the driver layer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ProcessFailure {
    /// The driver has no external process capability (e.g., simulated or offline-only context).
    Unsupported,
    /// The OS refused to spawn the configured program (missing binary, permissions, etc.).
    SpawnFailed,
    /// The process exceeded its bounded timeout and was killed (rule 18).
    TimedOut { timeout_ms: u64 },
    /// The process wrote more bytes to stdout than `max_output_bytes` (rule 18).
    OutputTooLarge { most_bytes: usize },
    /// The process was terminated by a signal instead of exiting normally.
    Signaled { signal: Option<i32> },
}

impl core::fmt::Display for ProcessFailure {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            ProcessFailure::Unsupported => {
                write!(out, "{}", "external credential processes are unavailable in this context")?
            }
            ProcessFailure::SpawnFailed => {
                write!(out, "{}", "could not spawn credential provider process")?
            }
            ProcessFailure::TimedOut { timeout_ms } => {
                write!(out, "{}{}{}", "credential provider timed out after ", timeout_ms, " ms")?
            }
            ProcessFailure::OutputTooLarge { most_bytes } => {
                write!(out, "{}{}{}", "credential provider stdout exceeded ", most_bytes, " bytes")?
            }
            ProcessFailure::Signaled { signal: Some(sig) } => {
                write!(out, "{}{}", "credential provider terminated by signal ", sig)?
            }
            ProcessFailure::Signaled { signal: None } => {
                write!(out, "{}", "credential provider terminated by a signal")?
            }
        };
        Ok(())
    }
}

/// Explicit driver seam for running external credential providers with a bounded timeout
/// (rules 14, 18, and 75).
pub trait CredentialProcess {
    fn run(
        &mut self,
        program: &str,
        args: &[&str],
        stdin: &[u8],
        extra_env: &[(&str, &str)],
        timeout_ms: u64,
        max_output_bytes: usize,
        alloc: Global,
    ) -> Result<ProcessOutput, ProcessFailure>;
}

/// Process runner that refuses external process execution cleanly (`ProcessFailure::Unsupported`).
#[derive(Clone, Copy, Default)]
pub struct NoCredentialProcess;

impl CredentialProcess for NoCredentialProcess {
    fn run(
        &mut self,
        _program: &str,
        _args: &[&str],
        _stdin: &[u8],
        _extra_env: &[(&str, &str)],
        _timeout_ms: u64,
        _max_output_bytes: usize,
        _alloc: Global,
    ) -> Result<ProcessOutput, ProcessFailure> {
        Err(ProcessFailure::Unsupported)
    }
}

/// Explicit Cargo credential and configuration files supplied by the driver (rule 75).
#[derive(Clone, Copy, Default)]
pub struct CredentialsFiles<'c> {
    /// Contents of `$CARGO_HOME/credentials.toml`, if present.
    pub credentials_toml: Option<&'c str>,
    /// Contents of legacy `$CARGO_HOME/credentials`, read when `credentials.toml` is absent.
    pub legacy_credentials: Option<&'c str>,
    /// Contents of `$CARGO_HOME/config.toml` (or legacy `$CARGO_HOME/config`), if present.
    pub cargo_config_toml: Option<&'c str>,
    /// Contents of project `.cargo/config.toml` (or legacy `.cargo/config`), higher precedence
    /// than `$CARGO_HOME/config.toml`.
    pub project_config_toml: Option<&'c str>,
}

/// Inputs to [`resolve_credential`].
#[derive(Clone, Copy)]
pub struct ResolveInput<'c> {
    /// Cargo registry name (e.g. `"my-private"` or [`DEFAULT_REGISTRY_NAME`]).
    pub registry_name: &'c str,
    /// Sparse index URL (e.g. `"sparse+https://registry.example.com/index/"`).
    pub index_url: &'c str,
    /// Explicit Cargo config/credentials file contents read by the driver.
    pub files: CredentialsFiles<'c>,
    /// Bounded timeout for external credential processes, in milliseconds.
    pub process_timeout_ms: u64,
    /// Maximum stdout bytes accepted from an external credential process.
    pub max_process_output_bytes: usize,
}

impl<'c> ResolveInput<'c> {
    pub const fn new(
        registry_name: &'c str,
        index_url: &'c str,
        files: CredentialsFiles<'c>,
    ) -> ResolveInput<'c> {
        ResolveInput {
            registry_name,
            index_url,
            files,
            process_timeout_ms: DEFAULT_PROCESS_TIMEOUT_MS,
            max_process_output_bytes: MAX_PROCESS_OUTPUT_BYTES,
        }
    }
}

/// Result of [`resolve_credential`] when no configuration or provider error occurred.
#[derive(PartialEq, Eq)]
pub enum ResolveOutcome {
    /// A valid credential was found and validated.
    Found(ResolvedCredential),
    /// No credential was configured; `checked_sources` lists the places checked for 401 diagnostics.
    Missing { registry: ArrayString<128>, checked_sources: ArrayString<256> },
}

/// Why resolving credentials for a registry failed loudly (rule 3: never silently fall back).
///
/// No variant ever carries raw token bytes or raw provider stdout.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AuthError {
    /// Reading an environment variable was refused by the `Env` capability.
    EnvAccess { registry: ArrayString<128>, var: ArrayString<128>, why: EnvReadError },
    /// A Cargo `credentials.toml` or `config.toml` file failed TOML parsing.
    MalformedToml { file: &'static str, line: usize, col: usize },
    /// A key inside `credentials.toml` or `config.toml` had the wrong type or invalid syntax.
    InvalidConfig { file: &'static str, field: &'static str, why: &'static str },
    /// A token read from an environment variable, file, or provider failed validation.
    InvalidToken { registry: ArrayString<128>, source: CredentialSource, why: TokenRefused },
    /// An unported OS keychain or built-in provider (`cargo:macos-keychain`, `cargo:libsecret`,
    /// `cargo:wincred`, `cargo:paseto`, ...) was configured (rule 3: loud refusal with remedy).
    UnportedProvider {
        registry: ArrayString<128>,
        provider: ArrayString<128>,
        env_var: ArrayString<128>,
    },
    /// Invoking `cargo:token-from-stdout` or an external credential-process provider failed.
    ProcessFailed { registry: ArrayString<128>, program: ArrayString<256>, failure: ProcessFailure },
    /// An external credential provider exited with a non-zero exit code.
    ProcessExitedNonZero {
        registry: ArrayString<128>,
        program: ArrayString<256>,
        exit_code: i32,
        stderr: ArrayString<MAX_STDERR_SNIPPET_BYTES>,
    },
    /// A `cargo:token-from-stdout` provider wrote non-UTF-8 bytes to stdout.
    ProcessNonUtf8 { registry: ArrayString<128>, program: ArrayString<256> },
    /// An external credential-process v1 provider returned invalid protocol JSON or `ok: false`.
    CredentialProcessProtocol {
        registry: ArrayString<128>,
        program: ArrayString<256>,
        detail: ArrayString<MAX_STDERR_SNIPPET_BYTES>,
    },
}

impl core::fmt::Display for AuthError {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            AuthError::EnvAccess { registry, var, why } => {
                write!(
                    out,
                    "{}{}{}{}{}{}",
                    "registry `",
                    registry.as_str(),
                    "`: environment variable `",
                    var.as_str(),
                    "` ",
                    why
                )?;
            }
            AuthError::MalformedToml { file, line, col } => {
                write!(
                    out,
                    "{}{}{}{}{}{}",
                    "failed to parse `", file, "` as TOML at line ", *line, ", column ", *col
                )?;
            }
            AuthError::InvalidConfig { file, field, why } => {
                write!(out, "{}{}{}{}{}{}", "invalid `", field, "` in `", file, "`: ", why)?;
            }
            AuthError::InvalidToken { registry, source, why } => {
                write!(
                    out,
                    "{}{}{}{}{}{}",
                    "registry `",
                    registry.as_str(),
                    "`: invalid token from ",
                    source,
                    ": ",
                    why
                )?;
            }
            AuthError::UnportedProvider { registry, provider, env_var } => {
                write!(
                    out,
                    "{}{}{}{}{}{}{}",
                    "registry `",
                    registry.as_str(),
                    "`: credential provider `",
                    provider.as_str(),
                    "` is not yet supported by blaze (no silent fallback); set `",
                    env_var.as_str(),
                    "` or configure "
                )?;
                if registry.as_str() == DEFAULT_REGISTRY_NAME {
                    write!(out, "{}", "`[registry] token = \"...\"`")?;
                } else {
                    write!(
                        out,
                        "{}{}{}",
                        "`[registries.",
                        registry.as_str(),
                        "] token = \"...\"`"
                    )?;
                }
                write!(out, "{}", " in `$CARGO_HOME/credentials.toml`")?;
            }
            AuthError::ProcessFailed { registry, program, failure } => {
                write!(
                    out,
                    "{}{}{}{}{}{}",
                    "registry `",
                    registry.as_str(),
                    "`: credential provider `",
                    program.as_str(),
                    "`: ",
                    failure
                )?;
            }
            AuthError::ProcessExitedNonZero { registry, program, exit_code, stderr } => {
                write!(
                    out,
                    "{}{}{}{}{}{}",
                    "registry `",
                    registry.as_str(),
                    "`: credential provider `",
                    program.as_str(),
                    "` exited with status ",
                    *exit_code
                )?;
                if !stderr.is_empty() {
                    write!(out, "{}{}", ": ", stderr.as_str())?;
                }
            }
            AuthError::ProcessNonUtf8 { registry, program } => {
                write!(
                    out,
                    "{}{}{}{}{}",
                    "registry `",
                    registry.as_str(),
                    "`: credential provider `",
                    program.as_str(),
                    "` wrote non-UTF-8 bytes to stdout"
                )?;
            }
            AuthError::CredentialProcessProtocol { registry, program, detail } => {
                write!(
                    out,
                    "{}{}{}{}{}{}",
                    "registry `",
                    registry.as_str(),
                    "`: credential-process provider `",
                    program.as_str(),
                    "`: ",
                    detail.as_str()
                )?;
            }
        };
        Ok(())
    }
}

/// Computes Cargo's normalized environment variable name for a registry.
///
/// - For `crates-io` (`DEFAULT_REGISTRY_NAME`): `CARGO_REGISTRY_<SUFFIX>` (e.g.
///   `CARGO_REGISTRY_TOKEN`).
/// - For a named registry `<name>`: `CARGO_REGISTRIES_<UPPER_UNDERSCORE_NAME>_<SUFFIX>` (e.g.
///   `"my-private"` + `"TOKEN"` -> `"CARGO_REGISTRIES_MY_PRIVATE_TOKEN"`).
pub fn registry_env_var_in<'a>(registry_name: &str, suffix: &str, alloc: Global) -> String {
    let mut out = String::new();
    if registry_name == DEFAULT_REGISTRY_NAME {
        write!(out, "{}{}", "CARGO_REGISTRY_", suffix).expect("writing formatted text");
        return out;
    }
    write!(out, "{}", "CARGO_REGISTRIES_").expect("writing formatted text");
    for ch in registry_name.chars() {
        if ch == '-' {
            out.push('_');
        } else {
            out.push(ch.to_ascii_uppercase());
        }
    }
    write!(out, "{}{}", "_", suffix).expect("writing formatted text");
    out
}

/// Finds the configured Cargo registry name whose `[registries.<name>] index` matches `index_url`.
///
/// Returns `Ok(Some("crates-io"))` for `crates.io`'s sparse index, checks project
/// `.cargo/config.toml` before `$CARGO_HOME/config.toml`, and normalizes trailing `/` slashes.
pub fn registry_name_for_index<'a>(
    index_url: &str,
    files: &CredentialsFiles<'_>,
    alloc: Global,
) -> Result<Option<String>, AuthError> {
    let target = normalize_index_url(index_url);
    if target == normalize_index_url(crate::index::request::CRATES_IO_INDEX) {
        return Ok(Some(String::from(DEFAULT_REGISTRY_NAME)));
    }
    for (file, maybe_text) in [
        (".cargo/config.toml", files.project_config_toml),
        ("$CARGO_HOME/config.toml", files.cargo_config_toml),
    ] {
        let Some(text) = maybe_text else { continue };
        let found = parse_toml_for_index_name(file, text, target, alloc)?;
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

fn normalize_index_url(url: &str) -> &str {
    let stripped = url.strip_prefix("sparse+").unwrap_or(url);
    stripped.trim_end_matches('/')
}

fn parse_toml_for_index_name<'a>(
    file: &'static str,
    text: &str,
    target: &str,
    alloc: Global,
) -> Result<Option<String>, AuthError> {
    {
        let entries = parse_cargo_toml(file, text, alloc)?;
        for entry in entries.iter() {
            // `[registries.<name>] index = "..."` -> path ["registries", name, "index"]
            let [a, b, c] = entry.path.as_slice() else { continue };
            let TomlVal::Str(idx) = &entry.value else { continue };
            if a.as_str() == "registries"
                && c.as_str() == "index"
                && normalize_index_url(idx.as_str()) == target
            {
                return Ok(Some(String::from(b.as_str())));
            }
        }
        Ok(None)
    }
}

/// Resolves credentials for a Cargo registry following Cargo's precedence order without ambient IO.
///
/// Precedence:
/// 1. `CARGO_REGISTRIES_<UPPER_UNDERSCORE_NAME>_TOKEN` (or `CARGO_REGISTRY_TOKEN` for `crates-io`),
/// 2. `$CARGO_HOME/credentials.toml` (or legacy `$CARGO_HOME/credentials` when `credentials.toml` is
///    absent) `[registries.<name>] token = "..."` (or `[registry] token = "..."` for `crates-io`),
/// 3. Configured `cargo:token-from-stdout <cmd>` or external credential-process v1 provider,
/// 4. Loud typed refusal for unported OS keychain providers (`cargo:macos-keychain`,
///    `cargo:libsecret`, `cargo:wincred`).
pub fn resolve_credential(
    input: &ResolveInput<'_>,
    env: &impl EnvLookup,
    process: &mut impl CredentialProcess,
    alloc: Global,
) -> Result<ResolveOutcome, AuthError> {
    if input.registry_name.len() > 4096
        || input.index_url.len() > crate::index::request::MAX_URL_BYTES
    {
        return Err(AuthError::InvalidConfig {
            file: "registry",
            field: "name or index",
            why: "registry identifier exceeds size limit",
        });
    }
    let registry = fixed_truncate::<128>(input.registry_name);
    let env_token_var = registry_env_var_in(input.registry_name, "TOKEN", alloc);
    let env_token_fixed = fixed_truncate::<128>(env_token_var.as_str());
    let mut checked = String::new();
    write!(checked, "{}{}{}", "`", env_token_var.as_str(), "`").expect("writing formatted text");

    // 1. Environment variable (`CARGO_REGISTRIES_<NAME>_TOKEN` / `CARGO_REGISTRY_TOKEN`).
    match env.get(env_token_var.as_str()) {
        Ok(Some(raw)) => {
            let source = CredentialSource::EnvVar { name: env_token_fixed };
            let token = AuthToken::new(raw).map_err(|why| AuthError::InvalidToken {
                registry,
                source,
                why,
            })?;
            return Ok(ResolveOutcome::Found(ResolvedCredential { registry, token, source }));
        }
        Ok(None) => {}
        Err(why) => {
            return Err(AuthError::EnvAccess { registry, var: env_token_fixed, why });
        }
    }

    // 2. `$CARGO_HOME/credentials.toml` (or legacy `$CARGO_HOME/credentials` when absent).
    let (cred_file_name, cred_text, cred_source) =
        match (input.files.credentials_toml, input.files.legacy_credentials) {
            (Some(text), Some(_) | None) => {
                ("$CARGO_HOME/credentials.toml", Some(text), CredentialSource::CredentialsToml)
            }
            (None, Some(text)) => {
                ("$CARGO_HOME/credentials", Some(text), CredentialSource::LegacyCredentials)
            }
            (None, None) => {
                ("$CARGO_HOME/credentials.toml", None, CredentialSource::CredentialsToml)
            }
        };
    write!(checked, "{}{}{}", ", `", cred_file_name, "`").expect("writing formatted text");

    if let Some(text) = cred_text {
        let maybe_token = extract_toml_token(cred_file_name, text, input.registry_name, alloc)?;
        if let Some(raw_token) = maybe_token {
            let token = AuthToken::new(raw_token.as_str())
                .map_err(|why| AuthError::InvalidToken { registry, source: cred_source, why })?;
            return Ok(ResolveOutcome::Found(ResolvedCredential {
                registry,
                token,
                source: cred_source,
            }));
        }
    }

    // 3 & 4. Explicit credential providers (per-registry first, then global-credential-providers).
    {
        let providers = collect_providers(input, env, alloc)?;
        for provider in providers.iter() {
            match provider {
                ProviderSpec::Token => {}
                ProviderSpec::Command { protocol, program, args } => {
                    let program = program.as_str();
                    let source = match protocol {
                        Protocol::Stdout => CredentialSource::token_from_stdout(program),
                        Protocol::Cargo => CredentialSource::credential_process(program),
                    };
                    let token =
                        run_provider(input, *protocol, program, args.as_slice(), process, alloc)?;
                    return Ok(ResolveOutcome::Found(ResolvedCredential {
                        registry,
                        token,
                        source,
                    }));
                }
                ProviderSpec::UnportedKeychain { provider } => {
                    return Err(AuthError::UnportedProvider {
                        registry,
                        provider: fixed_truncate(provider),
                        env_var: env_token_fixed,
                    });
                }
                ProviderSpec::UnportedBuiltin { provider } => {
                    return Err(AuthError::UnportedProvider {
                        registry,
                        provider: fixed_truncate(provider.as_str()),
                        env_var: env_token_fixed,
                    });
                }
            }
        }
        Ok(ResolveOutcome::Missing { registry, checked_sources: fixed_truncate(checked.as_str()) })
    }
}

#[derive(Clone, Copy)]
enum Protocol {
    Stdout,
    Cargo,
}

enum ProviderSpec {
    Token,
    Command { protocol: Protocol, program: CapString, args: CapVec<CapString> },
    UnportedKeychain { provider: &'static str },
    UnportedBuiltin { provider: CapString },
}

fn matches_registry_key(path: &[CapString], registry_name: &str, field: &str) -> bool {
    if registry_name == DEFAULT_REGISTRY_NAME {
        matches!(path, [a, b] if a.as_str() == "registry" && b.as_str() == field)
    } else {
        matches!(path, [a, b, c] if a.as_str() == "registries" && b.as_str() == registry_name && c.as_str() == field)
    }
}

fn extract_toml_token<'a>(
    file: &'static str,
    text: &str,
    registry_name: &str,
    alloc: Global,
) -> Result<Option<String>, AuthError> {
    {
        let entries = parse_cargo_toml(file, text, alloc)?;
        let mut found = None;
        for entry in entries.iter() {
            if matches_registry_key(entry.path.as_slice(), registry_name, "token") {
                match &entry.value {
                    TomlVal::Str(s) => found = Some(String::from(s.as_str())),
                    TomlVal::StrArray(_) | TomlVal::Other => {
                        return Err(AuthError::InvalidConfig {
                            file,
                            field: "token",
                            why: "must be a string",
                        });
                    }
                }
            }
        }
        Ok(found)
    }
}

fn collect_providers(
    input: &ResolveInput<'_>,
    env: &impl EnvLookup,
    alloc: Global,
) -> Result<CapVec<ProviderSpec>, AuthError> {
    let mut out = CapVec::<ProviderSpec>::new();

    // Per-registry env override: `CARGO_REGISTRIES_<NAME>_CREDENTIAL_PROVIDER` (or
    // `CARGO_REGISTRY_CREDENTIAL_PROVIDER` for `crates-io`).
    let env_provider_var = registry_env_var_in(input.registry_name, "CREDENTIAL_PROVIDER", alloc);
    match env.get(env_provider_var.as_str()) {
        Ok(Some(raw)) => {
            out.reserve(1);
            out.push(parse_provider_str("environment", "credential-provider", raw, alloc)?);
            return Ok(out);
        }
        Ok(None) => {}
        Err(why) => {
            return Err(AuthError::EnvAccess {
                registry: fixed_truncate(input.registry_name),
                var: fixed_truncate(env_provider_var.as_str()),
                why,
            });
        }
    }

    // Per-registry TOML `credential-provider` (project config > cargo config > credentials file).
    let cred_source = match (input.files.credentials_toml, input.files.legacy_credentials) {
        (Some(t), Some(_) | None) => ("$CARGO_HOME/credentials.toml", Some(t)),
        (None, Some(t)) => ("$CARGO_HOME/credentials", Some(t)),
        (None, None) => ("$CARGO_HOME/credentials.toml", None),
    };
    for (file, maybe_text) in [
        (".cargo/config.toml", input.files.project_config_toml),
        ("$CARGO_HOME/config.toml", input.files.cargo_config_toml),
        cred_source,
    ] {
        let Some(text) = maybe_text else { continue };
        if let Some(spec) = extract_per_registry_provider(file, text, input.registry_name, alloc)? {
            let spec = spec;
            out.reserve(1);
            out.push(spec);
            return Ok(out);
        }
    }

    // Global providers: `CARGO_REGISTRY_GLOBAL_CREDENTIAL_PROVIDERS`, then project config, then
    // `$CARGO_HOME/config.toml`. Cargo evaluates global-credential-providers from last to first.
    match env.get("CARGO_REGISTRY_GLOBAL_CREDENTIAL_PROVIDERS") {
        Ok(Some(raw)) => {
            if raw.len() > MAX_CREDENTIALS_BYTES || raw.split(',').count() > MAX_PROVIDER_ARGS {
                return Err(AuthError::InvalidConfig {
                    file: "environment",
                    field: "global-credential-providers",
                    why: "provider list exceeds limit",
                });
            }
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                // Cargo allows comma- or whitespace-separated list in env (or single provider).
                for entry in trimmed.rsplit(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    out.reserve(1);
                    out.push(parse_provider_str(
                        "environment",
                        "global-credential-providers",
                        entry,
                        alloc,
                    )?);
                }
                return Ok(out);
            }
        }
        Ok(None) => {}
        Err(why) => {
            return Err(AuthError::EnvAccess {
                registry: fixed_truncate(input.registry_name),
                var: fixed_truncate("CARGO_REGISTRY_GLOBAL_CREDENTIAL_PROVIDERS"),
                why,
            });
        }
    }

    for (file, maybe_text) in [
        (".cargo/config.toml", input.files.project_config_toml),
        ("$CARGO_HOME/config.toml", input.files.cargo_config_toml),
    ] {
        let Some(text) = maybe_text else { continue };
        let global = extract_global_providers(file, text, alloc)?;
        if !global.is_empty() {
            return Ok(global);
        }
        drop(global);
    }

    Ok(out)
}

fn extract_per_registry_provider(
    file: &'static str,
    text: &str,
    registry_name: &str,
    alloc: Global,
) -> Result<Option<ProviderSpec>, AuthError> {
    let entries = parse_cargo_toml(file, text, alloc)?;
    let mut found = None::<ProviderSpec>;
    for entry in entries.iter() {
        if matches_registry_key(entry.path.as_slice(), registry_name, "credential-provider") {
            let next = parse_provider_toml_val(file, "credential-provider", &entry.value, alloc)?;
            drop(core::mem::replace(&mut found, Some(next)));
        }
    }
    Ok(found)
}

fn extract_global_providers(
    file: &'static str,
    text: &str,
    alloc: Global,
) -> Result<CapVec<ProviderSpec>, AuthError> {
    let entries = parse_cargo_toml(file, text, alloc)?;
    let mut out = CapVec::<ProviderSpec>::new();
    for entry in entries.iter() {
        let [a, b] = entry.path.as_slice() else { continue };
        if a.as_str() == "registry" && b.as_str() == "global-credential-providers" {
            while let Some(spec) = out.pop() {
                drop(spec);
            }
            let TomlVal::StrArray(list) = &entry.value else {
                return Err(AuthError::InvalidConfig {
                    file,
                    field: "global-credential-providers",
                    why: "must be an array of provider strings",
                });
            };
            if list.len() > MAX_PROVIDER_ARGS {
                return Err(AuthError::InvalidConfig {
                    file,
                    field: "global-credential-providers",
                    why: "provider list exceeds limit",
                });
            }
            // Cargo evaluates `global-credential-providers` in reverse order (last wins).
            out.reserve(list.len());
            for s in list.iter().rev() {
                out.push(parse_provider_str(
                    file,
                    "global-credential-providers",
                    s.as_str(),
                    alloc,
                )?);
            }
        }
    }
    Ok(out)
}

fn parse_provider_toml_val(
    file: &'static str,
    field: &'static str,
    val: &TomlVal,
    alloc: Global,
) -> Result<ProviderSpec, AuthError> {
    match val {
        TomlVal::Str(s) => parse_provider_str(file, field, s.as_str(), alloc),
        TomlVal::StrArray(list) => {
            if list.len() > MAX_PROVIDER_ARGS {
                return Err(AuthError::InvalidConfig {
                    file,
                    field,
                    why: "too many arguments in credential-provider array",
                });
            }
            let mut parts = CapVec::with_capacity(list.len());
            for elem in list.iter() {
                parts.push(elem.as_str());
            }
            classify_provider_parts(file, field, parts.as_slice(), alloc)
        }
        TomlVal::Other => Err(AuthError::InvalidConfig {
            file,
            field,
            why: "must be a string or an array of strings",
        }),
    }
}

fn parse_provider_str(
    file: &'static str,
    field: &'static str,
    raw: &str,
    alloc: Global,
) -> Result<ProviderSpec, AuthError> {
    if raw.len() > MAX_CREDENTIALS_BYTES {
        return Err(AuthError::InvalidConfig {
            file,
            field,
            why: "credential provider exceeds size limit",
        });
    }
    let mut parts = CapVec::new();
    for token in raw.split_ascii_whitespace() {
        if parts.len() >= MAX_PROVIDER_ARGS {
            return Err(AuthError::InvalidConfig {
                file,
                field,
                why: "too many arguments in credential-provider string",
            });
        }
        parts.push(token);
    }
    classify_provider_parts(file, field, parts.as_slice(), alloc)
}

fn classify_provider_parts(
    file: &'static str,
    field: &'static str,
    parts: &[&str],
    alloc: Global,
) -> Result<ProviderSpec, AuthError> {
    let Some((&head, tail)) = parts.split_first() else {
        return Err(AuthError::InvalidConfig {
            file,
            field,
            why: "credential-provider must not be empty",
        });
    };
    let (protocol, command, arguments) = match head {
        PROVIDER_TOKEN => return Ok(ProviderSpec::Token),
        PROVIDER_MACOS_KEYCHAIN => {
            return Ok(ProviderSpec::UnportedKeychain { provider: PROVIDER_MACOS_KEYCHAIN });
        }
        PROVIDER_LIBSECRET => {
            return Ok(ProviderSpec::UnportedKeychain { provider: PROVIDER_LIBSECRET });
        }
        PROVIDER_WINCRED => {
            return Ok(ProviderSpec::UnportedKeychain { provider: PROVIDER_WINCRED });
        }
        PROVIDER_TOKEN_FROM_STDOUT => {
            let Some((&program, args)) = tail.split_first() else {
                return Err(AuthError::InvalidConfig {
                    file,
                    field,
                    why: "`cargo:token-from-stdout` requires a command to execute",
                });
            };
            (Protocol::Stdout, program, args)
        }
        other if other.starts_with("cargo:") => {
            return Ok(ProviderSpec::UnportedBuiltin { provider: CapString::from(other) });
        }
        _ => (Protocol::Cargo, head, tail),
    };
    let mut args = CapVec::<CapString>::with_capacity(arguments.len());
    for &arg in arguments {
        args.push(CapString::from(arg));
    }
    Ok(ProviderSpec::Command { protocol, program: CapString::from(command), args: args })
}

fn run_provider(
    input: &ResolveInput<'_>,
    protocol: Protocol,
    program: &str,
    args: &[CapString],
    process: &mut impl CredentialProcess,
    alloc: Global,
) -> Result<AuthToken, AuthError> {
    let plugin = matches!(protocol, Protocol::Cargo);
    let capacity = args.len() + usize::from(plugin);
    let mut arg_refs = CapVec::with_capacity(capacity);
    for a in args {
        arg_refs.push(a.as_str());
    }
    let mut stdin = String::new();
    if plugin {
        arg_refs.push("--cargo-plugin");
        encode_credential_request_in(input.index_url, Some(input.registry_name), &mut stdin);
    }
    let extra_env = build_provider_env(input);
    let most_bytes = input.max_process_output_bytes.min(MAX_PROCESS_OUTPUT_BYTES);
    let output = process
        .run(
            program,
            arg_refs.as_slice(),
            stdin.as_str().as_bytes(),
            &extra_env,
            input.process_timeout_ms,
            most_bytes,
            alloc,
        )
        .map_err(|failure| AuthError::ProcessFailed {
            registry: fixed_truncate(input.registry_name),
            program: fixed_truncate(program),
            failure,
        })?;
    let output = output;
    if output.stdout.len() > most_bytes {
        return Err(AuthError::ProcessFailed {
            registry: fixed_truncate(input.registry_name),
            program: fixed_truncate(program),
            failure: ProcessFailure::OutputTooLarge { most_bytes },
        });
    }
    if output.exit_code != 0 {
        return Err(AuthError::ProcessExitedNonZero {
            registry: fixed_truncate(input.registry_name),
            program: fixed_truncate(program),
            exit_code: output.exit_code,
            stderr: fixed_truncate(output.stderr.as_str().trim()),
        });
    }
    if plugin {
        return parse_credential_response_in(
            input.registry_name,
            program,
            output.stdout.as_slice(),
            alloc,
        );
    }
    // The public error names the provider and registry. Never include credential bytes.
    let Ok(text) = core::str::from_utf8(output.stdout.as_slice()) else {
        return Err(AuthError::ProcessNonUtf8 {
            registry: fixed_truncate(input.registry_name),
            program: fixed_truncate(program),
        });
    };
    let trimmed = text.trim_end_matches(['\r', '\n']);
    AuthToken::new(trimmed).map_err(|why| AuthError::InvalidToken {
        registry: fixed_truncate(input.registry_name),
        source: CredentialSource::token_from_stdout(program),
        why,
    })
}

fn build_provider_env<'c>(input: &ResolveInput<'c>) -> [(&'static str, &'c str); 2] {
    [
        ("CARGO_REGISTRY_INDEX_URL", input.index_url),
        ("CARGO_REGISTRY_NAME_OPT", input.registry_name),
    ]
}

/// Encodes a Cargo credential-process v1 `get` request line as RFC 8259 JSON.
pub fn encode_credential_request_in(
    index_url: &str,
    registry_name: Option<&str>,
    out: &mut String,
) {
    write!(out, "{}", "{\"v\":1,\"registry\":{\"index-url\":").expect("writing formatted text");
    write_json_str(index_url, out);
    if let Some(name) = registry_name {
        write!(out, "{}", ",\"name\":").expect("writing formatted text");
        write_json_str(name, out);
    }
    write!(out, "{}", "},\"kind\":\"get\",\"operation\":\"read\"}\n")
        .expect("writing formatted text");
}

fn write_json_str(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => {
                write!(out, "{}", "\\\"").expect("writing formatted text");
            }
            '\\' => {
                write!(out, "{}", "\\\\").expect("writing formatted text");
            }
            '\n' => {
                write!(out, "{}", "\\n").expect("writing formatted text");
            }
            '\r' => {
                write!(out, "{}", "\\r").expect("writing formatted text");
            }
            '\t' => {
                write!(out, "{}", "\\t").expect("writing formatted text");
            }
            c if u32::from(c) < 0x20 => {
                write!(out, "\\u{:04X}", u32::from(c)).expect("writing formatted text");
            }
            c => {
                out.push(c);
            }
        }
    }
    out.push('"');
}

/// Parses a Cargo credential-process v1 JSON response from `stdout` without ever echoing raw
/// stdout (which may contain secret tokens) into error messages.
pub fn parse_credential_response_in(
    registry_name: &str,
    program: &str,
    stdout: &[u8],
    alloc: Global,
) -> Result<AuthToken, AuthError> {
    let proto_err = |msg: &str| AuthError::CredentialProcessProtocol {
        registry: fixed_truncate(registry_name),
        program: fixed_truncate(program),
        detail: fixed_truncate(msg),
    };
    // JSON diagnostics can quote the offending character, which may belong to a token.
    // Keep the cause and offset while redacting all bytes from the provider.
    let json_err = |error: serde_json::Error| {
        let reason = if error.to_string().starts_with("a key the object already has: ") {
            "duplicate key"
        } else {
            match error.classify() {
                serde_json::error::Category::Io => "JSON input error",
                serde_json::error::Category::Syntax => "JSON syntax error",
                serde_json::error::Category::Data => "invalid JSON value",
                serde_json::error::Category::Eof => "unexpected end of response",
            }
        };
        let mut detail = ArrayString::<MAX_STDERR_SNIPPET_BYTES>::new();
        write!(
            detail,
            "{}{}{}{}{}{}",
            "invalid JSON at line ",
            error.line(),
            ", column ",
            error.column(),
            ": ",
            reason
        )
        .expect("writing formatted text");
        proto_err(detail.as_str())
    };
    if stdout.len() > MAX_PROCESS_OUTPUT_BYTES {
        return Err(proto_err("response exceeds the byte limit"));
    }
    if stdout.is_empty() {
        return Err(proto_err("response was empty"));
    }
    serde_json::from_slice::<blaze_json_check::UniqueObjectKeys>(stdout).map_err(json_err)?;
    let data: serde_json::Value = serde_json::from_slice(stdout).map_err(json_err)?;
    fn valid(value: &serde_json::Value, depth: usize) -> bool {
        match value {
            serde_json::Value::Array(items) => {
                depth < PROCESS_JSON_DEPTH && items.iter().all(|item| valid(item, depth + 1))
            }
            serde_json::Value::Object(fields) => {
                depth < PROCESS_JSON_DEPTH && fields.values().all(|item| valid(item, depth + 1))
            }
            serde_json::Value::Number(number) => {
                number.to_string().len() <= PROCESS_JSON_NUMBER_LEN
            }
            serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::String(_) => {
                true
            }
        }
    }
    if !valid(&data, 0) {
        return Err(proto_err("JSON nesting or numeric literal exceeds the limit"));
    }
    let Some(fields) = data.as_object() else {
        return Err(proto_err("response must be a JSON object"));
    };
    let version = match fields.get("v") {
        Some(value) if value.is_i64() || value.is_u64() => value.as_u64(),
        Some(_) => return Err(proto_err("`v` field must be an integer")),
        None => None,
    };
    let ok = match fields.get("ok") {
        Some(value) => {
            Some(value.as_bool().ok_or_else(|| proto_err("`ok` field must be a boolean"))?)
        }
        None => None,
    };
    let token = match fields.get("token") {
        Some(value) if value.is_null() => None,
        Some(value) => Some(String::from(
            value.as_str().ok_or_else(|| proto_err("`token` field must be a string"))?,
        )),
        None => None,
    };
    let mut errors = String::new();
    if let Some(items) = fields.get("errors").and_then(serde_json::Value::as_array) {
        for item in items {
            if let Some(message) = item.as_str() {
                if !errors.is_empty() {
                    errors.push_str("; ");
                }
                if errors.len() < MAX_STDERR_SNIPPET_BYTES {
                    errors.push_str(message);
                }
            }
        }
    }

    if version != Some(1) {
        return Err(proto_err(
            "unsupported credential-process protocol version (expected `\"v\": 1`)",
        ));
    }
    match ok {
        Some(true) => {
            let Some(raw) = token else {
                return Err(proto_err("response had `\"ok\": true` without a `token` field"));
            };
            AuthToken::new(raw.as_str()).map_err(|why| AuthError::InvalidToken {
                registry: fixed_truncate(registry_name),
                source: CredentialSource::credential_process(program),
                why,
            })
        }
        Some(false) => {
            let mut msg = String::new();
            msg.push_str("provider returned `\"ok\": false`");
            if !errors.is_empty() {
                msg.push_str(": ");
                msg.push_str(errors.as_str());
            }
            Err(AuthError::CredentialProcessProtocol {
                registry: fixed_truncate(registry_name),
                program: fixed_truncate(program),
                detail: fixed_truncate(msg.as_str()),
            })
        }
        None => Err(proto_err("response missing boolean `ok` field")),
    }
}

// ---- Bounded `#![no_std]` Cargo TOML credentials/config parser (no `Cargo.lock` changes) ----

const MAX_TOML_ENTRIES: usize = 4096;

enum TomlVal {
    Str(CapString),
    StrArray(CapVec<CapString>),
    Other,
}

struct TomlEntry {
    path: CapVec<CapString>,
    value: TomlVal,
}

enum TomlFrame {
    Array { strings: CapVec<CapString>, all_strings: bool },
    InlineTable { prefix: CapVec<CapString>, emit: bool, pending_path: Option<CapVec<CapString>> },
}

enum ParseValState {
    WantValue,
    AfterValue(Option<TomlVal>),
}

fn clone_path(prefix: &[CapString], extra: &[CapString], alloc: Global) -> CapVec<CapString> {
    let capacity = prefix.len() + extra.len();
    let mut out = CapVec::<CapString>::with_capacity(capacity);
    for p in prefix.iter().chain(extra) {
        out.push(CapString::from(p.as_str()));
    }
    out
}

struct TomlCursor<'t> {
    file: &'static str,
    text: &'t str,
    bytes: &'t [u8],
    at: usize,
}

impl<'t> TomlCursor<'t> {
    fn new(file: &'static str, text: &'t str) -> Self {
        let stripped = text.strip_prefix('\u{feff}').unwrap_or(text);
        Self { file, text: stripped, bytes: stripped.as_bytes(), at: 0 }
    }

    fn err(&self, at: usize) -> AuthError {
        let before = self.bytes.get(..at.min(self.bytes.len())).unwrap_or(&[]);
        let line = 1 + before.iter().filter(|&&b| b == b'\n').count();
        let line_start = before.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        let col = 1 + before
            .get(line_start..)
            .unwrap_or(&[])
            .iter()
            .filter(|&&b| b & 0xc0 != 0x80)
            .count();
        AuthError::MalformedToml { file: self.file, line, col }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn starts_with(&self, prefix: &[u8]) -> bool {
        self.bytes.get(self.at..).is_some_and(|rest| rest.starts_with(prefix))
    }

    fn skip_hws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.at += 1;
        }
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                self.at += 1;
            }
            if self.peek() == Some(b'#') {
                while let Some(b) = self.peek() {
                    self.at += 1;
                    if b == b'\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn skip_line_tail(&mut self) -> Result<(), AuthError> {
        self.skip_hws();
        match self.peek() {
            None => Ok(()),
            Some(b'#') => {
                while let Some(b) = self.peek() {
                    self.at += 1;
                    if b == b'\n' {
                        break;
                    }
                }
                Ok(())
            }
            Some(b'\n') => {
                self.at += 1;
                Ok(())
            }
            Some(b'\r') => {
                self.at += 1;
                if self.peek() == Some(b'\n') {
                    self.at += 1;
                    Ok(())
                } else {
                    Err(self.err(self.at))
                }
            }
            Some(_) => Err(self.err(self.at)),
        }
    }

    fn parse_key_part(&mut self, alloc: Global) -> Result<CapString, AuthError> {
        self.skip_hws();
        match self.peek() {
            Some(b'"' | b'\'') => self.parse_string(alloc),
            Some(_) => {
                let start = self.at;
                while let Some(b) = self.peek() {
                    if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
                        self.at += 1;
                    } else {
                        break;
                    }
                }
                if self.at == start {
                    return Err(self.err(start));
                }
                let Some(slice) = self.text.get(start..self.at) else {
                    return Err(self.err(start));
                };
                Ok(CapString::from(slice))
            }
            None => Err(self.err(self.at)),
        }
    }

    fn parse_dotted_key(&mut self, alloc: Global) -> Result<CapVec<CapString>, AuthError> {
        let mut parts = CapVec::<CapString>::new();
        loop {
            if parts.len() >= 32 {
                return Err(self.err(self.at));
            }
            parts.reserve(1);
            let part = self.parse_key_part(alloc)?;
            parts.push(part);
            self.skip_hws();
            if self.peek() == Some(b'.') {
                self.at += 1;
            } else {
                break;
            }
        }
        Ok(parts)
    }

    fn assignment_path(
        &mut self,
        prefix: &[CapString],
        alloc: Global,
    ) -> Result<CapVec<CapString>, AuthError> {
        let parts = self.parse_dotted_key(alloc)?;
        self.skip_hws();
        if self.peek() != Some(b'=') {
            return Err(self.err(self.at));
        }
        self.at += 1;
        // Each entry owns its expanded key. Bound repeated copies of a large table prefix.
        if prefix.len() + parts.len() > 64
            || prefix.iter().chain(parts.as_slice()).map(|p| p.as_str().len()).sum::<usize>() > 4096
        {
            return Err(self.err(self.at));
        }
        Ok(clone_path(prefix, parts.as_slice(), alloc))
    }

    fn parse_string(&mut self, alloc: Global) -> Result<CapString, AuthError> {
        let start = self.at;
        let Some(quote @ (b'"' | b'\'')) = self.peek() else { return Err(self.err(start)) };
        let quotes = [quote; 3];
        let multiline = self.starts_with(&quotes);
        let single = [quote];
        let delimiter: &[u8] = if multiline { &quotes } else { &single };
        self.at += delimiter.len();
        if multiline {
            if self.peek() == Some(b'\r') {
                self.at += 1;
            }
            if self.peek() == Some(b'\n') {
                self.at += 1;
            }
        }
        let body_start = self.at;
        let mut out = CapString::new();
        while let Some(b) = self.peek() {
            if self.starts_with(delimiter) {
                let end = self.at;
                self.at += delimiter.len();
                if quote == b'\'' {
                    let body = self.text.get(body_start..end).ok_or_else(|| self.err(start))?;
                    return Ok(CapString::from(body));
                }
                return Ok(out);
            }
            if !multiline && matches!(b, b'\n' | b'\r') {
                return Err(self.err(self.at));
            }
            if quote == b'\'' {
                self.at += 1;
            } else if b == b'\\' {
                self.at += 1;
                if multiline && matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                    while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                        self.at += 1;
                    }
                    continue;
                }
                self.parse_escape(&mut out)?;
            } else {
                out.push(self.next_char()?);
            }
        }
        Err(self.err(start))
    }

    fn parse_escape(&mut self, out: &mut CapString) -> Result<(), AuthError> {
        let pos = self.at;
        let Some(b) = self.peek() else { return Err(self.err(pos)) };
        self.at += 1;
        match b {
            b'"' => out.push('"'),
            b'\\' => out.push('\\'),
            b'b' => out.push('\u{0008}'),
            b'f' => out.push('\u{000C}'),
            b'n' => out.push('\n'),
            b'r' => out.push('\r'),
            b't' => out.push('\t'),
            b'u' => {
                let ch = self.parse_unicode_hex(4)?;
                out.push(ch);
            }
            b'U' => {
                let ch = self.parse_unicode_hex(8)?;
                out.push(ch);
            }
            _ => return Err(self.err(pos)),
        }
        Ok(())
    }

    fn parse_unicode_hex(&mut self, digits: usize) -> Result<char, AuthError> {
        let start = self.at;
        let Some(slice) = self.text.get(start..start + digits) else {
            return Err(self.err(start));
        };
        // Four or eight hex digits fit in u32. Report the first bad digit using
        // the public TOML file, line and column diagnostic.
        if let Some(offset) = slice.bytes().position(|byte| !byte.is_ascii_hexdigit()) {
            return Err(self.err(start + offset));
        }
        let Ok(code) = u32::from_str_radix(slice, 16) else {
            return Err(self.err(start));
        };
        let ch = char::from_u32(code).ok_or_else(|| self.err(start))?;
        self.at += digits;
        Ok(ch)
    }

    fn next_char(&mut self) -> Result<char, AuthError> {
        let rest = self.text.get(self.at..).ok_or_else(|| self.err(self.at))?;
        let ch = rest.chars().next().ok_or_else(|| self.err(self.at))?;
        self.at += ch.len_utf8();
        Ok(ch)
    }

    /// Parses one TOML value iteratively using an explicit bounded frame stack (no recursion).
    fn parse_value_entry(
        &mut self,
        root_path: CapVec<CapString>,
        out: &mut CapVec<TomlEntry>,
        alloc: Global,
    ) -> Result<(), AuthError> {
        let root_path = root_path;
        let mut frames = CapVec::<TomlFrame>::new();
        let mut state = ParseValState::WantValue;

        loop {
            match state {
                ParseValState::WantValue => {
                    if frames.len() > MAX_TOML_DEPTH {
                        return Err(self.err(self.at));
                    }
                    // Reserve before constructing a linear value. A failed growing push
                    // cannot tear down the rejected value's nested buffers.
                    match frames.last_mut() {
                        Some(TomlFrame::Array { strings, .. }) => {
                            if strings.len() <= MAX_PROVIDER_ARGS {
                                strings.reserve(1);
                            }
                        }
                        Some(TomlFrame::InlineTable { .. }) | None => out.reserve(1),
                    }
                    self.skip_hws();
                    match self.peek() {
                        Some(b'"' | b'\'') => {
                            let s = self.parse_string(alloc)?;
                            state = ParseValState::AfterValue(Some(TomlVal::Str(s)));
                        }
                        Some(b'[') => {
                            self.at += 1;
                            self.skip_ws_and_comments();
                            if self.peek() == Some(b']') {
                                self.at += 1;
                                state = ParseValState::AfterValue(Some(TomlVal::StrArray(
                                    CapVec::new(),
                                )));
                            } else {
                                frames.push(TomlFrame::Array {
                                    strings: CapVec::new(),
                                    all_strings: true,
                                });
                                state = ParseValState::WantValue;
                            }
                        }
                        Some(b'{') => {
                            self.at += 1;
                            self.skip_ws_and_comments();
                            if self.peek() == Some(b'}') {
                                self.at += 1;
                                state = ParseValState::AfterValue(None);
                            } else {
                                frames.reserve(1);
                                let (table_prefix, emit) = match frames.last() {
                                    None => (clone_path(root_path.as_slice(), &[], alloc), true),
                                    Some(TomlFrame::InlineTable {
                                        pending_path: Some(p),
                                        emit,
                                        ..
                                    }) => (clone_path(p.as_slice(), &[], alloc), *emit),
                                    Some(TomlFrame::InlineTable {
                                        pending_path: None,
                                        emit,
                                        ..
                                    }) => (CapVec::new(), *emit),
                                    Some(TomlFrame::Array { .. }) => (CapVec::new(), false),
                                };
                                let table_prefix = table_prefix;
                                let full_path =
                                    self.assignment_path(table_prefix.as_slice(), alloc)?;
                                frames.push(TomlFrame::InlineTable {
                                    prefix: table_prefix,
                                    emit,
                                    pending_path: Some(full_path),
                                });
                                state = ParseValState::WantValue;
                            }
                        }
                        Some(_) => {
                            // Bare scalar (boolean, integer, float, datetime): advance to delimiter.
                            let start = self.at;
                            while let Some(b) = self.peek() {
                                if matches!(b, b',' | b']' | b'}' | b'#' | b'\r' | b'\n') {
                                    break;
                                }
                                self.at += 1;
                            }
                            let Some(slice) = self.text.get(start..self.at) else {
                                return Err(self.err(start));
                            };
                            if slice.trim().is_empty() {
                                return Err(self.err(start));
                            }
                            state = ParseValState::AfterValue(Some(TomlVal::Other));
                        }
                        None => return Err(self.err(self.at)),
                    }
                }
                ParseValState::AfterValue(val) => match frames.pop() {
                    None => {
                        if let Some(v) = val {
                            if out.len() >= MAX_TOML_ENTRIES {
                                drop(v);
                                return Err(self.err(self.at));
                            }
                            out.push(TomlEntry { path: root_path, value: v });
                        }
                        return Ok(());
                    }
                    Some(TomlFrame::Array { mut strings, mut all_strings }) => {
                        match val {
                            Some(TomlVal::Str(s)) => {
                                if strings.len() <= MAX_PROVIDER_ARGS {
                                    strings.push(s);
                                } else {
                                    drop(s);
                                }
                            }
                            Some(other) => {
                                drop(other);
                                all_strings = false;
                            }
                            None => {
                                all_strings = false;
                            }
                        }
                        self.skip_ws_and_comments();
                        let close_array = match self.peek() {
                            Some(b',') => {
                                self.at += 1;
                                self.skip_ws_and_comments();
                                if self.peek() == Some(b']') {
                                    self.at += 1;
                                    true
                                } else {
                                    false
                                }
                            }
                            Some(b']') => {
                                self.at += 1;
                                true
                            }
                            Some(_) | None => {
                                drop(strings);
                                return Err(self.err(self.at));
                            }
                        };
                        if close_array {
                            let finished = if all_strings {
                                TomlVal::StrArray(strings)
                            } else {
                                drop(strings);
                                TomlVal::Other
                            };
                            state = ParseValState::AfterValue(Some(finished));
                        } else {
                            frames.push(TomlFrame::Array { strings, all_strings });
                            state = ParseValState::WantValue;
                        }
                    }
                    Some(TomlFrame::InlineTable { prefix, emit, pending_path }) => {
                        match (val, pending_path, emit) {
                            (Some(v), Some(path), true) => {
                                if out.len() >= MAX_TOML_ENTRIES {
                                    drop(v);
                                    drop(path);
                                    drop(prefix);
                                    return Err(self.err(self.at));
                                }
                                out.push(TomlEntry { path, value: v });
                            }
                            (v, path, true | false) => {
                                if let Some(v) = v {
                                    drop(v);
                                }
                                if let Some(path) = path {
                                    drop(path);
                                }
                            }
                        }
                        let prefix = prefix;
                        self.skip_ws_and_comments();
                        match self.peek() {
                            Some(b',') => {
                                self.at += 1;
                                self.skip_ws_and_comments();
                                if self.peek() == Some(b'}') {
                                    self.at += 1;
                                    state = ParseValState::AfterValue(None);
                                } else {
                                    let full_path =
                                        self.assignment_path(prefix.as_slice(), alloc)?;
                                    frames.push(TomlFrame::InlineTable {
                                        prefix: prefix,
                                        emit,
                                        pending_path: Some(full_path),
                                    });
                                    state = ParseValState::WantValue;
                                }
                            }
                            Some(b'}') => {
                                self.at += 1;
                                state = ParseValState::AfterValue(None);
                            }
                            Some(_) | None => return Err(self.err(self.at)),
                        }
                    }
                },
            }
        }
    }
}

fn parse_cargo_toml(
    file: &'static str,
    text: &str,
    alloc: Global,
) -> Result<CapVec<TomlEntry>, AuthError> {
    if text.len() > MAX_CREDENTIALS_BYTES {
        return Err(AuthError::InvalidConfig {
            file,
            field: "file",
            why: "exceeds maximum credentials file size (1 MiB)",
        });
    }
    let mut cur = TomlCursor::new(file, text);
    let free_path = |s: CapVec<CapString>| drop(s);
    let mut section = CapVec::new();
    let mut entries = CapVec::<TomlEntry>::new();

    loop {
        cur.skip_ws_and_comments();
        let Some(b) = cur.peek() else { break };
        if b == b'[' {
            let is_array_table = cur.starts_with(b"[[");
            cur.at += if is_array_table { 2 } else { 1 };
            let header = cur.parse_dotted_key(alloc)?;
            cur.skip_hws();
            if is_array_table {
                if !cur.starts_with(b"]]") {
                    return Err(cur.err(cur.at));
                }
                cur.at += 2;
            } else {
                if cur.peek() != Some(b']') {
                    return Err(cur.err(cur.at));
                }
                cur.at += 1;
            }
            cur.skip_line_tail()?;
            section = header;
            continue;
        }
        let full_path = cur.assignment_path(section.as_slice(), alloc)?;
        cur.parse_value_entry(full_path, &mut entries, alloc)?;
        cur.skip_line_tail()?;
    }

    Ok(entries)
}

mod debug {
    use core::fmt;

    use super::*;

    impl fmt::Debug for AuthToken {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("<redacted>")
        }
    }

    impl fmt::Debug for TokenRefused {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            fmt::Display::fmt(self, f)
        }
    }

    impl fmt::Debug for CredentialSource {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            fmt::Display::fmt(self, f)
        }
    }

    impl fmt::Debug for ResolvedCredential {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("ResolvedCredential")
                .field("registry", &self.registry.as_str())
                .field("token", &self.token)
                .field("source", &self.source)
                .finish()
        }
    }

    impl fmt::Debug for UnauthorizedInfo {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("UnauthorizedInfo")
                .field("registry", &self.registry.as_str())
                .field("source", &self.source.as_str())
                .field("token_sent", &self.token_sent)
                .finish()
        }
    }

    impl fmt::Debug for EnvReadError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            fmt::Display::fmt(self, f)
        }
    }

    impl fmt::Debug for ProcessOutput {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("ProcessOutput")
                .field("exit_code", &self.exit_code)
                .field("stdout", &"<redacted>")
                .field("stderr", &self.stderr.as_str())
                .finish()
        }
    }

    impl fmt::Debug for ProcessFailure {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            fmt::Display::fmt(self, f)
        }
    }

    impl fmt::Debug for ResolveOutcome {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                ResolveOutcome::Found(cred) => f.debug_tuple("Found").field(cred).finish(),
                ResolveOutcome::Missing { registry, checked_sources } => f
                    .debug_struct("Missing")
                    .field("registry", &registry.as_str())
                    .field("checked_sources", &checked_sources.as_str())
                    .finish(),
            }
        }
    }

    impl fmt::Debug for AuthError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            fmt::Display::fmt(self, f)
        }
    }
}
