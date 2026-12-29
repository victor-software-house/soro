//! Smart HTTP ref-lease push and zero-pack ref deletion built on `ctl-git`.

use std::{collections::BTreeMap, time::Duration};

use bok::Builder;
use ctl_git::{
    AllowedHosts, HttpAuth, Lease, PushError, PushOutcome, PushRequest,
    gix::{self, ObjectId},
    push_ref,
};
use reqwest::{
    StatusCode,
    blocking::Client,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue, USER_AGENT},
    redirect::Policy,
};
use soro_core::SyncAction;

use crate::{
    error::GitError,
    probe::{
        PktLine, auth_secrets, encode_auth_header, encode_pkt_line, parse_pkt_lines, redact_all,
    },
};

const DEFAULT_PUSH_TIMEOUT: Duration = Duration::from_secs(300);

fn default_user_agent() -> String {
    format!("soro-git/{}", env!("CARGO_PKG_VERSION"))
}

/// Shared Smart HTTP push context for applying planned ref actions.
#[derive(Debug, Builder)]
pub struct MirrorPushContext<'a> {
    /// Local `gix` repository that stores objects to push.
    pub repo: &'a gix::Repository,
    /// Target mirror Smart HTTP base URL.
    pub remote_url: &'a str,
    /// HTTP auth credentials for the target mirror.
    pub auth: &'a HttpAuth,
    /// Host allowlist and HTTPS policy.
    pub allowed_hosts: &'a AllowedHosts,
    /// HTTP `User-Agent` header value.
    #[bok(default = default_user_agent())]
    pub user_agent: String,
    /// Request timeout.
    #[bok(default = DEFAULT_PUSH_TIMEOUT)]
    pub timeout: Duration,
}

/// Result of applying one ref-level [`SyncAction`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefActionResult {
    /// Ref was pushed via `ctl-git` Smart HTTP push.
    Pushed {
        /// Full ref name pushed.
        ref_name: String,
        /// Push outcome reported by `ctl-git`.
        outcome: PushOutcome,
    },
    /// Ref was deleted via zero-pack Smart HTTP `git-receive-pack`.
    Deleted {
        /// Full ref name deleted.
        ref_name: String,
        /// Previous ref hash verified by lease.
        old_oid: String,
    },
    /// Action was not a Git ref write (handled by forge or local checkout).
    Skipped,
}

/// Executes one ref-level [`SyncAction`] with exact compare-and-swap ref
/// leases.
///
/// # Errors
///
/// Returns [`GitError::Push`] on lease mismatch or rejection,
/// [`GitError::Object`] on malformed OIDs, or [`GitError::HttpStatus`] /
/// [`GitError::Transport`] on delete transport errors.
pub fn execute_ref_action(
    ctx: &MirrorPushContext<'_>,
    action: &SyncAction,
) -> Result<RefActionResult, GitError> {
    match action {
        SyncAction::CreateRef { ref_name, new_oid } => {
            push_with_lease(ctx, ref_name, new_oid, Lease::ExpectAbsent)
        }
        SyncAction::FastForward {
            ref_name,
            old_oid,
            new_oid,
        }
        | SyncAction::ForceUpdate {
            ref_name,
            old_oid,
            new_oid,
        } => {
            let expected = parse_oid(old_oid)?;
            push_with_lease(ctx, ref_name, new_oid, Lease::ExpectOid(expected))
        }
        SyncAction::ArchiveDiverged {
            ref_name: _,
            archive_ref,
            upstream_oid,
            mirror_oid: _,
        } => push_with_lease(ctx, archive_ref, upstream_oid, Lease::ExpectAbsent),
        SyncAction::PruneRef { ref_name, old_oid } => {
            delete_ref_with_lease(ctx, ref_name, old_oid)?;
            Ok(RefActionResult::Deleted {
                ref_name: ref_name.clone(),
                old_oid: old_oid.clone(),
            })
        }
        SyncAction::IdentityMismatch {
            expected_repo_id: _,
            actual_repo_id: _,
            url: _,
        }
        | SyncAction::FollowRename {
            repo_id: _,
            old_url: _,
            new_url: _,
        }
        | SyncAction::PauseDeletedUpstream { repo_id: _, url: _ }
        | SyncAction::ArchiveDeletedUpstream { repo_id: _, url: _ }
        | SyncAction::FailDeletedUpstream { repo_id: _, url: _ }
        | SyncAction::ProvisionMirror {
            mirror_repo: _,
            create_repo: _,
            actions_change: _,
            patch_properties: _,
        }
        | SyncAction::FailDiverged {
            ref_name: _,
            upstream_oid: _,
            mirror_oid: _,
        }
        | SyncAction::PreserveDeleted {
            ref_name: _,
            mirror_oid: _,
        }
        | SyncAction::SyncRelease {
            tag: _,
            create_release: _,
            missing_assets: _,
        } => Ok(RefActionResult::Skipped),
    }
}

fn push_with_lease(
    ctx: &MirrorPushContext<'_>,
    ref_name: &str,
    new_oid_hex: &str,
    lease: Lease,
) -> Result<RefActionResult, GitError> {
    let new_oid = parse_oid(new_oid_hex)?;
    let req = PushRequest::builder()
        .repo(ctx.repo)
        .remote_url(ctx.remote_url)
        .ref_name(ref_name)
        .new_oid(new_oid)
        .lease(lease)
        .auth(ctx.auth)
        .allowed_hosts(ctx.allowed_hosts)
        .user_agent(ctx.user_agent.clone())
        .timeout(ctx.timeout)
        .build();
    let outcome = push_ref(&req)?;
    Ok(RefActionResult::Pushed {
        ref_name: ref_name.to_owned(),
        outcome,
    })
}

fn delete_ref_with_lease(
    ctx: &MirrorPushContext<'_>,
    ref_name: &str,
    expected_old_hex: &str,
) -> Result<(), GitError> {
    let expected_oid = parse_oid(expected_old_hex)?;
    let mut base_url = ctx.allowed_hosts.validate_url(ctx.remote_url)?;
    base_url.set_query(None);
    base_url.set_fragment(None);
    let _ = base_url.set_username("");
    let _ = base_url.set_password(None);
    let base = base_url.as_str().trim_end_matches('/');

    let auth_header = encode_auth_header(ctx.auth)?;
    let secrets = auth_secrets(Some(ctx.auth));
    let client = Client::builder()
        .redirect(Policy::none())
        .timeout(ctx.timeout)
        .build()
        .map_err(|err| GitError::Transport {
            phase: "build HTTP client",
            message: redact_all(&err.without_url().to_string(), &secrets),
        })?;

    let advertised = fetch_receive_refs(&client, base, &auth_header, &ctx.user_agent, &secrets)?;
    let actual_oid = advertised.get(ref_name).copied().filter(|id| !id.is_null());
    if actual_oid != Some(expected_oid) {
        return Err(GitError::Push(PushError::RemoteAdvanced {
            ref_name: ref_name.to_owned(),
            expected: Some(expected_oid),
            actual: actual_oid,
        }));
    }

    let null_oid = ObjectId::null(ctx.repo.object_hash());
    let cmd = format!(
        "{expected_oid} {null_oid} {ref_name}\0report-status agent={}\n",
        ctx.user_agent
    );
    let mut body = Vec::with_capacity(cmd.len() + 8);
    encode_pkt_line(cmd.as_bytes(), &mut body)?;
    body.extend_from_slice(b"0000");

    post_delete_pack(
        &client,
        base,
        auth_header,
        &ctx.user_agent,
        &secrets,
        body,
        ref_name,
    )
}

fn fetch_receive_refs(
    client: &Client,
    base: &str,
    auth_header: &HeaderValue,
    user_agent: &str,
    secrets: &[String],
) -> Result<BTreeMap<String, ObjectId>, GitError> {
    let info_url = format!("{base}/info/refs?service=git-receive-pack");
    let info_resp = client
        .get(&info_url)
        .header(AUTHORIZATION, auth_header.clone())
        .header(USER_AGENT, user_agent)
        .send()
        .map_err(|err| GitError::Transport {
            phase: "GET info/refs",
            message: redact_all(&err.without_url().to_string(), secrets),
        })?;
    let status = info_resp.status();
    let info_bytes = info_resp.bytes().map_err(|err| GitError::Transport {
        phase: "read info/refs response",
        message: redact_all(&err.without_url().to_string(), secrets),
    })?;
    if status != StatusCode::OK {
        return Err(GitError::HttpStatus {
            phase: "GET info/refs",
            status: status.as_u16(),
            message: redact_all(String::from_utf8_lossy(&info_bytes).trim(), secrets),
        });
    }
    parse_receive_refs(&info_bytes, secrets)
}

fn post_delete_pack(
    client: &Client,
    base: &str,
    auth_header: HeaderValue,
    user_agent: &str,
    secrets: &[String],
    body: Vec<u8>,
    ref_name: &str,
) -> Result<(), GitError> {
    let post_url = format!("{base}/git-receive-pack");
    let resp = client
        .post(&post_url)
        .header(AUTHORIZATION, auth_header)
        .header(USER_AGENT, user_agent)
        .header(CONTENT_TYPE, "application/x-git-receive-pack-request")
        .header(ACCEPT, "application/x-git-receive-pack-result")
        .body(body)
        .send()
        .map_err(|err| GitError::Transport {
            phase: "POST git-receive-pack",
            message: redact_all(&err.without_url().to_string(), secrets),
        })?;
    let post_status = resp.status();
    let resp_bytes = resp.bytes().map_err(|err| GitError::Transport {
        phase: "read git-receive-pack response",
        message: redact_all(&err.without_url().to_string(), secrets),
    })?;
    if post_status != StatusCode::OK {
        return Err(GitError::HttpStatus {
            phase: "POST git-receive-pack",
            status: post_status.as_u16(),
            message: redact_all(String::from_utf8_lossy(&resp_bytes).trim(), secrets),
        });
    }
    verify_delete_report(&resp_bytes, ref_name, secrets)
}

fn parse_receive_refs(
    body: &[u8],
    secrets: &[String],
) -> Result<BTreeMap<String, ObjectId>, GitError> {
    let packets = parse_pkt_lines(body, secrets)?;
    let mut iter = packets.into_iter().peekable();
    match iter.next() {
        Some(PktLine::Payload(line))
            if line.strip_suffix(b"\n").unwrap_or(&line) == b"# service=git-receive-pack" => {}
        _ => {
            return Err(GitError::Protocol {
                message: "unexpected git-receive-pack header".to_owned(),
            });
        }
    }
    if matches!(iter.peek(), Some(PktLine::Flush)) {
        let _ = iter.next();
    }
    let mut refs = BTreeMap::new();
    let mut first = true;
    for packet in iter {
        let PktLine::Payload(raw) = packet else {
            break;
        };
        let line = raw.strip_suffix(b"\n").unwrap_or(&raw);
        let head = if first {
            first = false;
            line.iter()
                .position(|&byte| byte == 0)
                .and_then(|nul| line.split_at_checked(nul))
                .map_or(line, |(head, _)| head)
        } else {
            line
        };
        let head_str = String::from_utf8_lossy(head);
        let Some((hex, name)) = head_str.split_once(' ') else {
            continue;
        };
        if name == "capabilities^{}" {
            continue;
        }
        let oid = parse_oid(hex)?;
        refs.insert(name.to_owned(), oid);
    }
    Ok(refs)
}

fn verify_delete_report(body: &[u8], ref_name: &str, secrets: &[String]) -> Result<(), GitError> {
    let packets = parse_pkt_lines(body, secrets)?;
    let mut ref_ok = false;
    for packet in packets {
        let PktLine::Payload(raw) = packet else {
            continue;
        };
        let text = redact_all(
            String::from_utf8_lossy(raw.strip_suffix(b"\n").unwrap_or(&raw)).trim(),
            secrets,
        );
        match text.split_once(' ') {
            Some(("ok", ok_ref)) if ok_ref == ref_name => ref_ok = true,
            Some(("ng", detail)) => {
                return Err(GitError::Protocol {
                    message: format!("remote rejected delete of {ref_name}: {detail}"),
                });
            }
            _ => {}
        }
    }
    if !ref_ok {
        return Err(GitError::Protocol {
            message: format!("remote did not confirm delete of {ref_name}"),
        });
    }
    Ok(())
}

fn parse_oid(hex: &str) -> Result<ObjectId, GitError> {
    ObjectId::from_hex(hex.as_bytes()).map_err(|err| GitError::Object {
        oid: hex.to_owned(),
        reason: err.to_string(),
    })
}
