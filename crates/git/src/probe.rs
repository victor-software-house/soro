//! Pure-Rust Git local and Smart HTTP `info/refs` ref discovery with zero
//! pack transfer.

use std::{collections::BTreeMap, path::Path};
#[cfg(feature = "push")]
use std::{collections::BTreeSet, str, time::Duration};

#[cfg(feature = "push")]
use base64::{Engine as _, engine::general_purpose::STANDARD};
#[cfg(feature = "push")]
use bok::Builder;
use ctl_git::gix;
#[cfg(feature = "push")]
use ctl_git::{AllowedHosts, HttpAuth};
#[cfg(feature = "push")]
use reqwest::{
    StatusCode, Url,
    blocking::Client,
    header::{AUTHORIZATION, HeaderValue, LOCATION, USER_AGENT},
    redirect::Policy,
};

use crate::error::GitError;

#[cfg(feature = "push")]
const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(feature = "push")]
const MAX_INFO_REFS_REDIRECTS: usize = 5;

#[cfg(feature = "push")]
fn default_user_agent() -> String {
    format!("soro-git/{}", env!("CARGO_PKG_VERSION"))
}

/// Request options for [`discover_upload_refs`].
#[cfg(feature = "push")]
#[cfg_attr(docsrs, doc(cfg(feature = "push")))]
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

/// Live ref snapshot returned by local inspection or Smart HTTP
/// `info/refs?service=git-upload-pack`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRefSnapshot {
    /// Upstream default branch parsed from `HEAD` or
    /// `symref=HEAD:refs/heads/<name>`.
    pub default_branch: Option<String>,
    /// Advertised branch names mapped to 40-hex commit hashes.
    pub branches: BTreeMap<String, String>,
    /// Advertised tag names mapped to 40-hex object hashes (peeled `^{}`
    /// entries excluded).
    pub tags: BTreeMap<String, String>,
}

#[cfg(feature = "push")]
#[derive(Debug, Clone)]
pub(crate) struct UploadDiscovery {
    pub(crate) snapshot: RemoteRefSnapshot,
    pub(crate) capabilities: BTreeSet<String>,
    pub(crate) resolved_base_url: String,
}

/// Reads advertised branches, tags, and symbolic `HEAD` from a local bare or
/// working-tree Git repository via `gix` without spawning `git`.
///
/// # Errors
///
/// Returns [`GitError::Object`] if opening the repository or reading refs
/// fails.
pub fn discover_local_refs(repo_path: &Path) -> Result<RemoteRefSnapshot, GitError> {
    let repo = gix::open(repo_path).map_err(|err| GitError::Object {
        oid: String::from("HEAD"),
        reason: format!("open local remote {}: {err}", repo_path.display()),
    })?;
    let default_branch = repo
        .head()
        .ok()
        .and_then(|head| head.referent_name().map(|name| name.as_bstr().to_string()))
        .and_then(|full| full.strip_prefix("refs/heads/").map(str::to_owned));
    let branches = collect_local_prefix(&repo, "refs/heads/")?;
    let tags = collect_local_prefix(&repo, "refs/tags/")?;
    Ok(RemoteRefSnapshot {
        default_branch,
        branches,
        tags,
    })
}

fn collect_local_prefix(
    repo: &gix::Repository,
    prefix: &str,
) -> Result<BTreeMap<String, String>, GitError> {
    let platform = repo.references().map_err(|err| GitError::Object {
        oid: prefix.to_owned(),
        reason: err.to_string(),
    })?;
    let iter = platform.prefixed(prefix).map_err(|err| GitError::Object {
        oid: prefix.to_owned(),
        reason: err.to_string(),
    })?;
    let mut out = BTreeMap::new();
    for reference in iter.flatten() {
        let full = reference.name().as_bstr().to_string();
        if let Some(short) = full.strip_prefix(prefix)
            && let Some(oid) = reference.try_id()
        {
            out.insert(short.to_owned(), oid.to_string());
        }
    }
    Ok(out)
}

/// Probes a Git remote over Smart HTTP `info/refs?service=git-upload-pack`
/// without downloading any pack data.
///
/// # Errors
///
/// Returns [`GitError::Push`] if URL or host validation fails,
/// [`GitError::Transport`] or [`GitError::HttpStatus`] on HTTP errors, or
/// [`GitError::Protocol`] when pkt-line framing is malformed.
#[cfg(feature = "push")]
#[cfg_attr(docsrs, doc(cfg(feature = "push")))]
pub fn discover_upload_refs(request: &ProbeRequest<'_>) -> Result<RemoteRefSnapshot, GitError> {
    discover_upload_refs_detailed(request).map(|discovered| discovered.snapshot)
}

#[cfg(feature = "push")]
pub(crate) fn discover_upload_refs_detailed(
    request: &ProbeRequest<'_>,
) -> Result<UploadDiscovery, GitError> {
    let mut base_url = request.allowed_hosts.validate_url(request.remote_url)?;
    base_url.set_query(None);
    base_url.set_fragment(None);
    let _ = base_url.set_username("");
    let _ = base_url.set_password(None);
    let initial_base = base_url.as_str().trim_end_matches('/').to_owned();

    let client = Client::builder()
        .redirect(Policy::none())
        .timeout(request.timeout)
        .build()
        .map_err(|err| GitError::Transport {
            phase: "build HTTP client",
            message: err.without_url().to_string(),
        })?;

    let secrets = auth_secrets(request.auth);
    let (resolved_base_url, bytes) = fetch_info_refs_with_redirects(
        &client,
        &initial_base,
        request.allowed_hosts,
        request.auth,
        &request.user_agent,
        &secrets,
    )?;

    let (snapshot, capabilities) = parse_upload_pack_refs(&bytes, &secrets)?;
    Ok(UploadDiscovery {
        snapshot,
        capabilities,
        resolved_base_url,
    })
}

#[cfg(feature = "push")]
fn fetch_info_refs_with_redirects(
    client: &Client,
    initial_base: &str,
    allowed_hosts: &AllowedHosts,
    auth: Option<&HttpAuth>,
    user_agent: &str,
    secrets: &[String],
) -> Result<(String, Vec<u8>), GitError> {
    let mut current_base = initial_base.to_owned();
    let mut current_url = format!("{current_base}/info/refs?service=git-upload-pack");

    for hop in 0..=MAX_INFO_REFS_REDIRECTS {
        let mut req = client.get(&current_url).header(USER_AGENT, user_agent);
        if let Some(creds) = auth {
            req = req.header(AUTHORIZATION, encode_auth_header(creds)?);
        }
        let response = req.send().map_err(|err| GitError::Transport {
            phase: "GET info/refs",
            message: redact_all(&err.without_url().to_string(), secrets),
        })?;
        let status = response.status();
        if status.is_redirection() && hop < MAX_INFO_REFS_REDIRECTS {
            let next = resolve_validated_redirect(
                &current_url,
                response.headers().get(LOCATION),
                allowed_hosts,
            )?;
            current_base = strip_info_refs_suffix(&next, &current_base);
            current_url = next;
            continue;
        }
        let bytes = response.bytes().map_err(|err| GitError::Transport {
            phase: "read info/refs response",
            message: redact_all(&err.without_url().to_string(), secrets),
        })?;
        if status != StatusCode::OK {
            return Err(GitError::HttpStatus {
                phase: "GET info/refs",
                status: status.as_u16(),
                message: redact_all(String::from_utf8_lossy(&bytes).trim(), secrets),
            });
        }
        return Ok((current_base, bytes.to_vec()));
    }
    Err(GitError::Protocol {
        message: "too many redirects while querying info/refs".to_owned(),
    })
}

#[cfg(feature = "push")]
fn resolve_validated_redirect(
    current_url: &str,
    location: Option<&HeaderValue>,
    allowed_hosts: &AllowedHosts,
) -> Result<String, GitError> {
    let loc_str = location
        .and_then(|hdr| hdr.to_str().ok())
        .ok_or_else(|| GitError::Protocol {
            message: "info/refs redirect omitted Location header".to_owned(),
        })?;
    let base = Url::parse(current_url).map_err(|err| GitError::Protocol {
        message: format!("invalid current info/refs URL: {err}"),
    })?;
    let joined = base.join(loc_str).map_err(|err| GitError::Protocol {
        message: format!("invalid info/refs redirect URL: {err}"),
    })?;
    let validated = allowed_hosts.validate_url(joined.as_str())?;
    Ok(validated.into())
}

#[cfg(feature = "push")]
fn strip_info_refs_suffix(redirected_url: &str, fallback_base: &str) -> String {
    let without_query = redirected_url
        .split_once('?')
        .map_or(redirected_url, |(left, _)| left);
    without_query
        .strip_suffix("/info/refs")
        .map_or_else(|| fallback_base.to_owned(), str::to_owned)
}

#[cfg(feature = "push")]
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

#[cfg(feature = "push")]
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
        HttpAuth::Bearer(secret) if !secret.is_empty() => vec![secret.clone()],
        HttpAuth::Bearer(_) => Vec::new(),
    }
}

#[cfg(feature = "push")]
pub(crate) fn redact_all(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_owned();
    for secret in secrets {
        if !secret.is_empty() {
            out = out.replace(secret, "<redacted>");
        }
    }
    out
}

#[cfg(feature = "push")]
#[derive(Debug)]
pub(crate) enum PktLine {
    Flush,
    Payload(Vec<u8>),
}

#[cfg(feature = "push")]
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

#[cfg(feature = "push")]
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

#[cfg(feature = "push")]
fn parse_upload_pack_refs(
    body: &[u8],
    secrets: &[String],
) -> Result<(RemoteRefSnapshot, BTreeSet<String>), GitError> {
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
    let mut capabilities = BTreeSet::new();
    let mut branches = BTreeMap::new();
    let mut tags = BTreeMap::new();
    let mut first_line = true;

    for packet in iter {
        let PktLine::Payload(raw) = packet else {
            break;
        };
        let line = raw.strip_suffix(b"\n").unwrap_or(&raw);
        let (head, caps_opt) = split_first_ref_caps(line, &mut first_line);
        if let Some(caps_raw) = caps_opt {
            parse_capabilities(caps_raw, &mut default_branch, &mut capabilities);
        }
        record_advertised_ref(head, &mut branches, &mut tags);
    }

    Ok((
        RemoteRefSnapshot {
            default_branch,
            branches,
            tags,
        },
        capabilities,
    ))
}

#[cfg(feature = "push")]
fn split_first_ref_caps<'a>(line: &'a [u8], first_line: &mut bool) -> (&'a [u8], Option<&'a [u8]>) {
    if !*first_line {
        return (line, None);
    }
    *first_line = false;
    line.iter()
        .position(|&byte| byte == 0)
        .and_then(|nul| line.split_at_checked(nul))
        .map_or((line, None), |(head, tail)| {
            (head, tail.split_first().map(|(_, rest)| rest))
        })
}

#[cfg(feature = "push")]
fn parse_capabilities(
    caps_raw: &[u8],
    default_branch: &mut Option<String>,
    capabilities: &mut BTreeSet<String>,
) {
    let caps_str = String::from_utf8_lossy(caps_raw);
    for cap in caps_str.split_whitespace() {
        if let Some(target) = cap.strip_prefix("symref=HEAD:refs/heads/") {
            *default_branch = Some(target.to_owned());
        }
        let name = cap.split_once('=').map_or(cap, |(key, _)| key);
        capabilities.insert(name.to_owned());
    }
}

#[cfg(feature = "push")]
fn record_advertised_ref(
    head: &[u8],
    branches: &mut BTreeMap<String, String>,
    tags: &mut BTreeMap<String, String>,
) {
    let head_str = String::from_utf8_lossy(head);
    let Some((hex_oid, ref_name)) = head_str.split_once(' ') else {
        return;
    };
    if ref_name == "capabilities^{}" || ref_name.ends_with("^{}") {
        return;
    }
    if let Some(branch) = ref_name.strip_prefix("refs/heads/") {
        branches.insert(branch.to_owned(), hex_oid.to_owned());
    } else if let Some(tag) = ref_name.strip_prefix("refs/tags/") {
        tags.insert(tag.to_owned(), hex_oid.to_owned());
    }
}
