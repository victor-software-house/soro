//! Smart HTTP `git-upload-pack` transport for [`super::fetch_remote`].

use std::{collections::BTreeSet, str, time::Duration};

use ctl_git::{
    AllowedHosts, HttpAuth,
    gix::{self, ObjectId, objs::Exists as _},
};
use reqwest::{
    StatusCode,
    blocking::Client,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT},
    redirect::Policy,
};

use super::{
    FetchOutcome, FetchRequest, apply_fetched_refs, open_repo, pack_unpack::unpack_pack_into_repo,
    parse_oid, remote_host,
};
use crate::{
    error::GitError,
    probe::{
        ProbeRequest, RemoteRefSnapshot, auth_secrets, discover_upload_refs, encode_auth_header,
        encode_pkt_line, redact_all,
    },
};

pub(super) fn fetch_smart_http(
    request: &FetchRequest<'_>,
    url: &str,
) -> Result<FetchOutcome, GitError> {
    let allowed = request
        .allowed_hosts
        .cloned()
        .unwrap_or_else(|| build_hosts_for_url(url));
    let snapshot = discover_upload_refs(
        &ProbeRequest::builder()
            .remote_url(url)
            .allowed_hosts(&allowed)
            .maybe_auth(request.auth)
            .timeout(request.timeout)
            .build(),
    )?;

    let dst = open_repo(request.repo_dir)?;
    let wants = collect_missing_wants(&dst, &snapshot)?;
    let objects_written = if wants.is_empty() {
        0
    } else {
        let haves = collect_local_haves(&dst);
        let pack = post_upload_pack(url, &allowed, request.auth, request.timeout, &wants, &haves)?;
        unpack_pack_into_repo(&dst, &pack)?
    };

    apply_fetched_refs(&dst, request.remote_name, &snapshot)?;
    Ok(FetchOutcome {
        snapshot,
        objects_written,
    })
}

fn build_hosts_for_url(url: &str) -> AllowedHosts {
    let host = remote_host(url);
    let hosts = AllowedHosts::new([host]);
    if url.starts_with("http://") {
        hosts.allow_insecure_loopback_http()
    } else {
        hosts
    }
}

fn collect_missing_wants(
    dst: &gix::Repository,
    snapshot: &RemoteRefSnapshot,
) -> Result<Vec<ObjectId>, GitError> {
    let mut wants = BTreeSet::new();
    for hex in snapshot.branches.values().chain(snapshot.tags.values()) {
        let oid = parse_oid(hex)?;
        if !dst.objects.exists(&oid) {
            wants.insert(oid);
        }
    }
    Ok(wants.into_iter().collect())
}

fn collect_local_haves(dst: &gix::Repository) -> Vec<ObjectId> {
    let Ok(platform) = dst.references() else {
        return Vec::new();
    };
    let mut haves = BTreeSet::new();
    if let Ok(iter) = platform.all() {
        for reference in iter.flatten() {
            if let Some(oid) = reference.try_id() {
                haves.insert(oid.detach());
            }
        }
    }
    haves.into_iter().take(64).collect()
}

fn post_upload_pack(
    remote_url: &str,
    allowed_hosts: &AllowedHosts,
    auth: Option<&HttpAuth>,
    timeout: Duration,
    wants: &[ObjectId],
    haves: &[ObjectId],
) -> Result<Vec<u8>, GitError> {
    let mut base_url = allowed_hosts.validate_url(remote_url)?;
    base_url.set_query(None);
    base_url.set_fragment(None);
    let _ = base_url.set_username("");
    let _ = base_url.set_password(None);
    let base = base_url.as_str().trim_end_matches('/');

    let secrets = auth_secrets(auth);
    let user_agent = format!("soro-git/{}", env!("CARGO_PKG_VERSION"));
    let body = build_upload_pack_request(wants, haves, &user_agent)?;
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
    user_agent: &str,
) -> Result<Vec<u8>, GitError> {
    let mut out = Vec::new();
    for (idx, oid) in wants.iter().enumerate() {
        let line = if idx == 0 {
            format!("want {oid} ofs-delta side-band-64k agent={user_agent}\n")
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
