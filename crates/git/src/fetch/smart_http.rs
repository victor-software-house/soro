//! Smart HTTP `git-upload-pack` transport for [`super::fetch_remote`].

use std::{collections::BTreeSet, str, time::Duration};

use ctl_git::{
    AllowedHosts, HttpAuth,
    gix::{self, ObjectId},
};
use reqwest::{
    StatusCode,
    blocking::Client,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT},
    redirect::Policy,
};

use super::{
    ClosureCache, FetchOutcome, FetchRequest, apply_fetched_refs, is_object_closure_present,
    pack_unpack::unpack_pack_into_repo,
};
use crate::{
    error::GitError,
    probe::{
        ProbeRequest, RemoteRefSnapshot, auth_secrets, discover_upload_refs_detailed,
        encode_auth_header, encode_pkt_line, redact_all,
    },
    repo_io::{allowed_hosts_for_url, open_repo, parse_oid},
};

const MAX_HAVES: usize = 64;

pub(super) fn fetch_smart_http(
    request: &FetchRequest<'_>,
    url: &str,
) -> Result<FetchOutcome, GitError> {
    let allowed = request
        .allowed_hosts
        .cloned()
        .unwrap_or_else(|| allowed_hosts_for_url(url));
    let discovered = discover_upload_refs_detailed(
        &ProbeRequest::builder()
            .remote_url(url)
            .allowed_hosts(&allowed)
            .maybe_auth(request.auth)
            .timeout(request.timeout)
            .build(),
    )?;

    let dst = open_repo(request.repo_dir)?;
    let mut closure_cache = ClosureCache::new();
    let wants = collect_missing_wants(&dst, &discovered.snapshot, &mut closure_cache)?;
    let objects_written = if wants.is_empty() {
        0
    } else {
        let haves: Vec<ObjectId> = collect_local_haves(&dst, request.remote_name)
            .into_iter()
            .filter(|&oid| is_object_closure_present(&dst, oid, &mut closure_cache))
            .collect();
        let pack = post_upload_pack(
            &discovered.resolved_base_url,
            &allowed,
            request.auth,
            request.timeout,
            &wants,
            &haves,
            &discovered.capabilities,
        )?;
        if pack.is_empty() {
            return Err(GitError::Protocol {
                message: "git-upload-pack returned an empty pack for requested objects".to_owned(),
            });
        }
        let count = unpack_pack_into_repo(&dst, &pack)?;
        verify_wants_present(&dst, &wants)?;
        count
    };

    apply_fetched_refs(&dst, request.remote_name, &discovered.snapshot)?;
    Ok(FetchOutcome {
        snapshot: discovered.snapshot,
        objects_written,
    })
}

fn collect_missing_wants(
    dst: &gix::Repository,
    snapshot: &RemoteRefSnapshot,
    cache: &mut ClosureCache,
) -> Result<Vec<ObjectId>, GitError> {
    let mut wants = BTreeSet::new();
    for hex in snapshot.branches.values().chain(snapshot.tags.values()) {
        let oid = parse_oid(hex)?;
        if !is_object_closure_present(dst, oid, cache) {
            wants.insert(oid);
        }
    }
    Ok(wants.into_iter().collect())
}

fn verify_wants_present(dst: &gix::Repository, wants: &[ObjectId]) -> Result<(), GitError> {
    let mut cache = ClosureCache::new();
    for &oid in wants {
        if !is_object_closure_present(dst, oid, &mut cache) {
            return Err(GitError::Object {
                oid: oid.to_string(),
                reason: "requested object closure incomplete after pack unpack".to_owned(),
            });
        }
    }
    Ok(())
}

fn collect_local_haves(dst: &gix::Repository, remote_name: &str) -> Vec<ObjectId> {
    let mut seen = BTreeSet::new();
    let mut ordered = Vec::new();
    if let Ok(head) = dst.head()
        && let Some(id) = head.id()
    {
        push_have(id.detach(), &mut seen, &mut ordered);
    }
    let remote_prefix = format!("refs/remotes/{remote_name}/");
    append_prefixed_haves(dst, &remote_prefix, &mut seen, &mut ordered);
    append_prefixed_haves(dst, "refs/heads/", &mut seen, &mut ordered);
    append_prefixed_haves(dst, "refs/tags/", &mut seen, &mut ordered);
    ordered
}

fn append_prefixed_haves(
    dst: &gix::Repository,
    prefix: &str,
    seen: &mut BTreeSet<ObjectId>,
    ordered: &mut Vec<ObjectId>,
) {
    if ordered.len() >= MAX_HAVES {
        return;
    }
    let Ok(platform) = dst.references() else {
        return;
    };
    if let Ok(iter) = platform.prefixed(prefix) {
        for oid in iter.flatten().filter_map(|reference| reference.try_id()) {
            push_have(oid.detach(), seen, ordered);
            if ordered.len() >= MAX_HAVES {
                break;
            }
        }
    }
}

fn push_have(oid: ObjectId, seen: &mut BTreeSet<ObjectId>, ordered: &mut Vec<ObjectId>) {
    if ordered.len() < MAX_HAVES && seen.insert(oid) {
        ordered.push(oid);
    }
}

fn post_upload_pack(
    base_url_str: &str,
    allowed_hosts: &AllowedHosts,
    auth: Option<&HttpAuth>,
    timeout: Duration,
    wants: &[ObjectId],
    haves: &[ObjectId],
    capabilities: &BTreeSet<String>,
) -> Result<Vec<u8>, GitError> {
    let mut base_url = allowed_hosts.validate_url(base_url_str)?;
    base_url.set_query(None);
    base_url.set_fragment(None);
    let _ = base_url.set_username("");
    let _ = base_url.set_password(None);
    let base = base_url.as_str().trim_end_matches('/');

    let secrets = auth_secrets(auth);
    let user_agent = format!("soro-git/{}", env!("CARGO_PKG_VERSION"));
    let body = build_upload_pack_request(wants, haves, capabilities, &user_agent)?;
    let client = Client::builder()
        .redirect(Policy::none())
        .timeout(timeout)
        .build()
        .map_err(|err| GitError::Transport {
            phase: "build HTTP client",
            message: redact_all(&err.without_url().to_string(), &secrets),
        })?;

    let post_url = format!("{base}/git-upload-pack");
    let mut req = client
        .post(&post_url)
        .header(USER_AGENT, &user_agent)
        .header(CONTENT_TYPE, "application/x-git-upload-pack-request")
        .header(ACCEPT, "application/x-git-upload-pack-result")
        .body(body);
    if let Some(creds) = auth {
        req = req.header(AUTHORIZATION, encode_auth_header(creds)?);
    }

    let resp = req.send().map_err(|err| GitError::Transport {
        phase: "POST git-upload-pack",
        message: redact_all(&err.without_url().to_string(), &secrets),
    })?;
    let status = resp.status();
    let bytes = resp.bytes().map_err(|err| GitError::Transport {
        phase: "read git-upload-pack response",
        message: redact_all(&err.without_url().to_string(), &secrets),
    })?;
    if status != StatusCode::OK {
        return Err(GitError::HttpStatus {
            phase: "POST git-upload-pack",
            status: status.as_u16(),
            message: redact_all(String::from_utf8_lossy(&bytes).trim(), &secrets),
        });
    }
    extract_pack_from_upload_response(&bytes, &secrets)
}

fn build_upload_pack_request(
    wants: &[ObjectId],
    haves: &[ObjectId],
    capabilities: &BTreeSet<String>,
    user_agent: &str,
) -> Result<Vec<u8>, GitError> {
    let mut caps = Vec::new();
    if capabilities.contains("ofs-delta") {
        caps.push("ofs-delta".to_owned());
    }
    if capabilities.contains("side-band-64k") {
        caps.push("side-band-64k".to_owned());
    } else if capabilities.contains("side-band") {
        caps.push("side-band".to_owned());
    }
    caps.push(format!("agent={user_agent}"));
    let cap_suffix = caps.join(" ");

    let mut out = Vec::new();
    for (idx, oid) in wants.iter().enumerate() {
        let line = if idx == 0 {
            format!("want {oid} {cap_suffix}\n")
        } else {
            format!("want {oid}\n")
        };
        encode_pkt_line(line.as_bytes(), &mut out)?;
    }
    out.extend_from_slice(b"0000");
    for oid in haves {
        let line = format!("have {oid}\n");
        encode_pkt_line(line.as_bytes(), &mut out)?;
    }
    encode_pkt_line(b"done\n", &mut out)?;
    Ok(out)
}

fn extract_pack_from_upload_response(body: &[u8], secrets: &[String]) -> Result<Vec<u8>, GitError> {
    if body.starts_with(b"PACK") {
        return Ok(body.to_vec());
    }
    let mut pos = 0_usize;
    let mut pack = Vec::new();
    while pos < body.len() {
        if let Some(rest) = body.get(pos..).filter(|slice| slice.starts_with(b"PACK")) {
            pack.extend_from_slice(rest);
            return Ok(pack);
        }
        if let Some(payload) = read_upload_pkt(body, &mut pos, secrets)? {
            handle_upload_payload(payload, secrets, &mut pack)?;
        }
    }
    Ok(pack)
}

fn read_upload_pkt<'a>(
    body: &'a [u8],
    pos: &mut usize,
    secrets: &[String],
) -> Result<Option<&'a [u8]>, GitError> {
    let len_bytes = body.get(*pos..*pos + 4).ok_or_else(|| GitError::Protocol {
        message: "truncated upload-pack pkt-line header".to_owned(),
    })?;
    let len_str = str::from_utf8(len_bytes).map_err(|err| GitError::Protocol {
        message: format!("non-utf8 upload-pack pkt-line header: {err}"),
    })?;
    let len = usize::from_str_radix(len_str, 16).map_err(|err| GitError::Protocol {
        message: redact_all(
            &format!("bad upload-pack pkt-line `{len_str}`: {err}"),
            secrets,
        ),
    })?;
    match len {
        0 => {
            *pos += 4;
            Ok(None)
        }
        1..=3 => Err(GitError::Protocol {
            message: format!("invalid upload-pack pkt-line length {len}"),
        }),
        valid => {
            let payload = body
                .get(*pos + 4..*pos + valid)
                .ok_or_else(|| GitError::Protocol {
                    message: "truncated upload-pack pkt-line payload".to_owned(),
                })?;
            *pos += valid;
            Ok(Some(payload))
        }
    }
}

fn handle_upload_payload(
    payload: &[u8],
    secrets: &[String],
    pack: &mut Vec<u8>,
) -> Result<(), GitError> {
    if payload == b"NAK\n" || payload.starts_with(b"ACK ") {
        return Ok(());
    }
    if let Some(err_msg) = payload.strip_prefix(b"ERR ") {
        return Err(GitError::Protocol {
            message: redact_all(String::from_utf8_lossy(err_msg).trim(), secrets),
        });
    }
    match payload.split_first() {
        Some((&1, data)) => {
            pack.extend_from_slice(data);
            Ok(())
        }
        Some((&2, _progress)) => Ok(()),
        Some((&3, err_bytes)) => Err(GitError::Protocol {
            message: redact_all(String::from_utf8_lossy(err_bytes).trim(), secrets),
        }),
        _ => Ok(()),
    }
}
