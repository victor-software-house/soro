//! Pure-Rust Git Smart HTTP `info/refs` ref discovery with zero pack transfer.

use std::{collections::BTreeMap, str, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use bok::Builder;
use ctl_git::{AllowedHosts, HttpAuth};
use reqwest::{
    StatusCode,
    blocking::Client,
    header::{AUTHORIZATION, HeaderValue, USER_AGENT},
    redirect::Policy,
};

use crate::error::GitError;

const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(30);

fn default_user_agent() -> String {
    format!("soro-git/{}", env!("CARGO_PKG_VERSION"))
}

/// Request options for [`discover_upload_refs`].
#[derive(Debug, Builder)]
pub struct ProbeRequest<'a> {
    /// Smart HTTP repository base URL (for example
    /// `https://github.com/acme/demo.git`).
    pub remote_url: &'a str,
    /// Host allowlist and scheme policy enforced before any HTTP call.
    pub allowed_hosts: &'a AllowedHosts,
    /// Optional HTTP authentication credentials.
    pub auth: Option<&'a HttpAuth>,
    /// HTTP `User-Agent` header value.
    #[bok(default = default_user_agent())]
    pub user_agent: String,
    /// Connect and read timeout.
    #[bok(default = DEFAULT_PROBE_TIMEOUT)]
    pub timeout: Duration,
}

/// Live ref snapshot returned by `info/refs?service=git-upload-pack`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRefSnapshot {
    /// Upstream default branch parsed from `symref=HEAD:refs/heads/<name>`.
    pub default_branch: Option<String>,
    /// Advertised branch names mapped to 40-hex commit hashes.
    pub branches: BTreeMap<String, String>,
    /// Advertised tag names mapped to 40-hex object hashes (peeled `^{}`
    /// entries excluded).
    pub tags: BTreeMap<String, String>,
}

/// Probes a Git remote over Smart HTTP `info/refs?service=git-upload-pack`
/// without downloading any pack data.
///
/// # Errors
///
/// Returns [`GitError::Push`] if URL or host validation fails,
/// [`GitError::Transport`] or [`GitError::HttpStatus`] on HTTP errors, or
/// [`GitError::Protocol`] when pkt-line framing is malformed.
pub fn discover_upload_refs(request: &ProbeRequest<'_>) -> Result<RemoteRefSnapshot, GitError> {
    let mut base_url = request.allowed_hosts.validate_url(request.remote_url)?;
    base_url.set_query(None);
    base_url.set_fragment(None);
    let _ = base_url.set_username("");
    let _ = base_url.set_password(None);
    let base = base_url.as_str().trim_end_matches('/');

    let client = Client::builder()
        .redirect(Policy::none())
        .timeout(request.timeout)
        .build()
        .map_err(|err| GitError::Transport {
            phase: "build HTTP client",
            message: err.without_url().to_string(),
        })?;

    let secrets = auth_secrets(request.auth);
    let info_url = format!("{base}/info/refs?service=git-upload-pack");
    let mut req = client
        .get(&info_url)
        .header(USER_AGENT, &request.user_agent);
    if let Some(auth) = request.auth {
        req = req.header(AUTHORIZATION, encode_auth_header(auth)?);
    }

    let response = req.send().map_err(|err| GitError::Transport {
        phase: "GET info/refs",
        message: redact_all(&err.without_url().to_string(), &secrets),
    })?;

    let status = response.status();
    let bytes = response.bytes().map_err(|err| GitError::Transport {
        phase: "read info/refs response",
        message: redact_all(&err.without_url().to_string(), &secrets),
    })?;
    if status != StatusCode::OK {
        return Err(GitError::HttpStatus {
            phase: "GET info/refs",
            status: status.as_u16(),
            message: redact_all(String::from_utf8_lossy(&bytes).trim(), &secrets),
        });
    }

    parse_upload_pack_refs(&bytes, &secrets)
}

pub(crate) fn encode_auth_header(auth: &HttpAuth) -> Result<HeaderValue, GitError> {
    let raw = match auth {
        HttpAuth::Basic { username, secret } => {
            let encoded = STANDARD.encode(format!("{username}:{secret}"));
            format!("Basic {encoded}")
        }
        HttpAuth::Bearer(secret) => format!("Bearer {secret}"),
    };
    let mut header = HeaderValue::from_str(&raw)
        .ok()
        .ok_or_else(|| GitError::Protocol {
            message: "invalid characters in HTTP auth header".to_owned(),
        })?;
    header.set_sensitive(true);
    Ok(header)
}

pub(crate) fn auth_secrets(auth: Option<&HttpAuth>) -> Vec<String> {
    let Some(creds) = auth else {
        return Vec::new();
    };
    match creds {
        HttpAuth::Basic { username, secret } => {
            let mut out = Vec::new();
            if !secret.is_empty() {
                out.push(secret.clone());
            }
            let encoded = STANDARD.encode(format!("{username}:{secret}"));
            if !encoded.is_empty() {
                out.push(encoded);
            }
            out
        }
        HttpAuth::Bearer(secret) => (!secret.is_empty())
            .then(|| vec![secret.clone()])
            .unwrap_or_default(),
    }
}

pub(crate) fn redact_all(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_owned();
    for secret in secrets {
        if !secret.is_empty() {
            out = out.replace(secret, "<redacted>");
        }
    }
    out
}

#[derive(Debug)]
pub(crate) enum PktLine {
    Flush,
    Payload(Vec<u8>),
}

pub(crate) fn parse_pkt_lines(input: &[u8], secrets: &[String]) -> Result<Vec<PktLine>, GitError> {
    let mut out = Vec::new();
    let mut pos = 0_usize;
    while pos < input.len() {
        let len_bytes = input.get(pos..pos + 4).ok_or_else(|| GitError::Protocol {
            message: "truncated pkt-line length prefix".to_owned(),
        })?;
        let len_str = str::from_utf8(len_bytes).map_err(|err| GitError::Protocol {
            message: format!("non-utf8 pkt-line length: {err}"),
        })?;
        let len = usize::from_str_radix(len_str, 16).map_err(|err| GitError::Protocol {
            message: redact_all(&format!("bad pkt-line hex `{len_str}`: {err}"), secrets),
        })?;
        if len == 0 {
            out.push(PktLine::Flush);
            pos += 4;
            continue;
        }
        if len < 4 {
            return Err(GitError::Protocol {
                message: format!("invalid pkt-line length {len}"),
            });
        }
        let end = pos + len;
        let payload = input.get(pos + 4..end).ok_or_else(|| GitError::Protocol {
            message: "truncated pkt-line payload".to_owned(),
        })?;
        out.push(PktLine::Payload(payload.to_vec()));
        pos = end;
    }
    Ok(out)
}

pub(crate) fn encode_pkt_line(payload: &[u8], out: &mut Vec<u8>) -> Result<(), GitError> {
    let total = payload.len() + 4;
    if total > 0xffff {
        return Err(GitError::Protocol {
            message: format!("pkt-line payload too large ({total} bytes)"),
        });
    }
    let header = format!("{total:04x}");
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(payload);
    Ok(())
}

fn parse_upload_pack_refs(body: &[u8], secrets: &[String]) -> Result<RemoteRefSnapshot, GitError> {
    let packets = parse_pkt_lines(body, secrets)?;
    let mut iter = packets.into_iter().peekable();

    match iter.next() {
        Some(PktLine::Payload(line))
            if line.strip_suffix(b"\n").unwrap_or(&line) == b"# service=git-upload-pack" => {}
        _ => {
            return Err(GitError::Protocol {
                message: "unexpected git-upload-pack header".to_owned(),
            });
        }
    }
    if matches!(iter.peek(), Some(PktLine::Flush)) {
        let _ = iter.next();
    }

    let mut default_branch = None;
    let mut branches = BTreeMap::new();
    let mut tags = BTreeMap::new();
    let mut first_line = true;

    for packet in iter {
        let PktLine::Payload(raw) = packet else {
            break;
        };
        let line = raw.strip_suffix(b"\n").unwrap_or(&raw);
        let (head, caps_opt) = if first_line {
            first_line = false;
            line.iter()
                .position(|&byte| byte == 0)
                .and_then(|nul| line.split_at_checked(nul))
                .map_or((line, None), |(head, tail)| {
                    (head, tail.split_first().map(|(_, rest)| rest))
                })
        } else {
            (line, None)
        };

        if let Some(caps_raw) = caps_opt {
            let caps_str = String::from_utf8_lossy(caps_raw);
            for cap in caps_str.split_whitespace() {
                if let Some(target) = cap.strip_prefix("symref=HEAD:refs/heads/") {
                    default_branch = Some(target.to_owned());
                }
            }
        }

        let head_str = String::from_utf8_lossy(head);
        let Some((hex_oid, ref_name)) = head_str.split_once(' ') else {
            continue;
        };
        if ref_name == "capabilities^{}" || ref_name.ends_with("^{}") {
            continue;
        }
        if let Some(branch) = ref_name.strip_prefix("refs/heads/") {
            branches.insert(branch.to_owned(), hex_oid.to_owned());
        } else if let Some(tag) = ref_name.strip_prefix("refs/tags/") {
            tags.insert(tag.to_owned(), hex_oid.to_owned());
        }
    }

    Ok(RemoteRefSnapshot {
        default_branch,
        branches,
        tags,
    })
}
