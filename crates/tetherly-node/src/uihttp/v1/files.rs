// SPDX-License-Identifier: Apache-2.0 OR MIT
use super::*;

/// `POST /transfers/{id}/cancel`: aborts one active transfer; returns the
/// updated transfers resource.
pub(super) async fn cancel_transfer(node: &Node, id: &str) -> Handled {
    node.cancel_transfer(id).await.map_err(core_error)?;
    Ok(json(200, &crate::apiv1::model::transfers(node)))
}

/// `DELETE /inbox/{name}`: removes one received file; returns the updated
/// inbox resource.
pub(super) fn delete_inbox_file(node: &Node, name: &str) -> Handled {
    node.delete_inbox_file(name).map_err(core_error)?;
    Ok(json(200, &crate::apiv1::model::inbox(node, None, None)))
}

/// `POST /inbox/{name}/open`: reveals the file with the OS opener. §162a
/// returns the open report (name + on-disk path) instead of an empty 204 so
/// the CLI's human/JSON printers keep the legacy detail level; both client
/// transports tolerate a body where they used to see 204.
pub(super) async fn open_inbox_file(
    node: &Node,
    name: &str,
    body: &[u8],
    granted: Option<crate::apitoken::Tier>,
) -> Handled {
    // Name comes from the path; the body (optional) is parsed for strictness
    // parity with other v1 POSTs but carries nothing today.
    let _req: Option<tetherly_api::InboxOpenRequest> = if body.iter().all(u8::is_ascii_whitespace) {
        None
    } else {
        Some(parse_body(body)?)
    };
    if node
        .inbox_report(None, None)
        .files
        .iter()
        .all(|f| f.name != name)
    {
        return Err(error(
            ErrorCode::NotFound,
            format!("no such inbox file: {name}"),
        ));
    }
    let opener = node.opener();
    let (name, node) = (name.to_string(), node.clone_handle());
    let rep =
        tokio::task::spawn_blocking(move || node.open_inbox_file(Some(&name), opener.as_ref()))
            .await
            .map_err(|_| error(ErrorCode::Internal, "open task failed"))?
            .map_err(core_error)?;
    let shown = redact_inbox_open_path(granted, rep.name.as_deref(), &rep.path);
    Ok(json(
        200,
        &tetherly_api::InboxOpenReport {
            name: rep.name,
            path: shown,
        },
    ))
}

/// `POST /inbox` (no name): reveals the inbox directory itself. §162a keeps
/// the CLI's `inbox open` (name omitted) on the v1 surface; the report's
/// `name` is null to mirror the directory branch of the legacy report.
pub(super) async fn open_inbox_dir(node: &Node, granted: Option<crate::apitoken::Tier>) -> Handled {
    let opener = node.opener();
    let node = node.clone_handle();
    let rep = tokio::task::spawn_blocking(move || node.open_inbox_file(None, opener.as_ref()))
        .await
        .map_err(|_| error(ErrorCode::Internal, "open task failed"))?
        .map_err(core_error)?;
    let shown = redact_inbox_open_path(granted, rep.name.as_deref(), &rep.path);
    Ok(json(
        200,
        &tetherly_api::InboxOpenReport {
            name: rep.name,
            path: shown,
        },
    ))
}

/// P3: the OS opener runs inside the daemon, so a remote caller never needs
/// the absolute on-disk path. Only the Admin tier (the local operator's CLI)
/// keeps the real path; lower tiers get an inbox-relative name.
pub(in crate::uihttp) fn redact_inbox_open_path(
    granted: Option<crate::apitoken::Tier>,
    name: Option<&str>,
    path: &str,
) -> String {
    if granted >= Some(crate::apitoken::Tier::Admin) {
        return path.to_string();
    }
    match name {
        Some(name) => format!("inbox/{name}"),
        None => "inbox".to_string(),
    }
}

// ---- §162b: file-domain handlers (offers / send / outbox / storage) ----

/// `POST /offers/accept` | `POST /offers/reject`: one offer by `id`, or every
/// pending offer from `peer` with `all` (legacy decision semantics; the
/// v1 report folds both shapes).
pub(super) async fn post_file_decision(
    node: &Node,
    query: Option<&str>,
    body: &[u8],
    accept: bool,
) -> Handled {
    let req: tetherly_api::FileDecisionRequest = parse_body(body)?;
    let peer = req.peer.clone().or_else(|| profile_filter(query, "peer"));
    let id = req.id.clone().or_else(|| profile_filter(query, "id"));
    let all = req.all.unwrap_or(false);
    if all || (id.is_none() && peer.is_some()) {
        let rep = if accept {
            node.batch_accept_files(peer.as_deref()).await
        } else {
            node.batch_reject_files(peer.as_deref()).await
        }
        .map_err(core_error)?;
        Ok(json(200, &crate::apiv1::model::file_decision_batch(rep)))
    } else if let Some(id) = id {
        let rep = if accept {
            node.user_accept_file_reported(&id).await
        } else {
            node.user_reject_file_reported(&id).await
        }
        .map_err(core_error)?;
        Ok(json(
            200,
            &crate::apiv1::model::file_decision_single(accept, rep),
        ))
    } else {
        Err(error(
            ErrorCode::BadRequest,
            "missing required 'id', 'all', or 'peer' parameter",
        ))
    }
}

/// Resolve the single-peer send target: explicit peer must be connected;
/// empty falls to the only live peer (legacy ambiguity preserved).
pub(super) fn resolve_send_target(
    node: &Node,
    peer: Option<&str>,
) -> Result<tetherly_core::DeviceId, UiResponse> {
    let peers = node.live_peers();
    match peer.filter(|s| !s.is_empty()) {
        Some(raw) => {
            let id = node
                .resolve_peer(raw)
                .map_err(|e| error(ErrorCode::BadRequest, format!("bad peer id: {e}")))?;
            if peers.iter().any(|p| p.device_id == id) {
                Ok(id)
            } else {
                Err(error(ErrorCode::BadRequest, "peer is not connected"))
            }
        }
        None => match peers.len() {
            0 => Err(error(ErrorCode::Conflict, "no connected peer")),
            1 => Ok(peers[0].device_id.clone()),
            _ => Err(error(
                ErrorCode::BadRequest,
                "multiple peers connected; pass peer (tdev_…)",
            )),
        },
    }
}

/// Decode inline `data_base64` (path OR bytes must be present).
pub(super) fn decode_send_data(
    node: &Node,
    path: &Option<String>,
    data_base64: &Option<String>,
) -> Result<SendSource, UiResponse> {
    if let Some(b64) = data_base64 {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64.as_bytes())
            .map_err(|_| error(ErrorCode::BadRequest, "invalid base64"))?;
        if bytes.len() as u64 > tetherly_core::FILE_MAX {
            return Err(error(
                ErrorCode::BadRequest,
                "file exceeds FILE_MAX (64 GiB)",
            ));
        }
        return Ok(SendSource::Bytes(bytes));
    }
    let Some(path_str) = path else {
        return Err(error(
            ErrorCode::BadRequest,
            "either path or data_base64 must be provided",
        ));
    };
    let requested = std::path::Path::new(path_str);
    let canonical = node
        .validate_send_source_path(requested)
        .map_err(core_error)?;
    Ok(SendSource::Path(canonical))
}

pub(super) enum SendSource {
    Path(std::path::PathBuf),
    Bytes(Vec<u8>),
}

/// v0.2.89 `POST /shelf`: register local files (metadata only).
pub(super) async fn post_shelf(node: &Node, body: &[u8]) -> Handled {
    let req: tetherly_api::ShelfAddRequest = parse_body_strict(body)?;
    if req.paths.is_empty() {
        return Err(error(ErrorCode::BadRequest, "paths must not be empty"));
    }
    if req.paths.len() > tetherly_core::shelf::SHELF_MAX_ENTRIES {
        return Err(error(ErrorCode::BadRequest, "too many paths"));
    }
    Ok(json(200, &node.shelf_add(req.paths).await))
}

/// v0.2.89 `DELETE /shelf/{id}`.
pub(super) async fn delete_shelf(node: &Node, id: &str) -> Handled {
    if node.shelf_remove(id).await {
        Ok(no_content())
    } else {
        Err(error(
            ErrorCode::NotFound,
            format!("no such shelf item: {id}"),
        ))
    }
}

/// v0.2.89 `POST /shelf/{owner}/{id}/fetch`: pull a peer's shelf file.
pub(super) async fn post_shelf_fetch(node: &Node, owner: &str, id: &str) -> Handled {
    let owner = node
        .resolve_peer(owner)
        .map_err(|e| error(ErrorCode::BadRequest, format!("bad peer id: {e}")))?;
    node.shelf_fetch(&owner, id).await.map_err(core_error)?;
    Ok(json(202, &serde_json::json!({ "requested": true })))
}

/// v0.2.89 `POST /drag/probe`: the Windows probe child reports its result.
pub(super) fn post_drag_probe(node: &Node, body: &[u8]) -> Handled {
    let rep: tetherly_api::DragProbeReport = parse_body_strict(body)?;
    if rep.paths.len() > 256 {
        return Err(error(ErrorCode::BadRequest, "too many paths"));
    }
    if node.complete_drag_probe(rep.probe_id, rep.paths) {
        Ok(no_content())
    } else {
        Err(error(ErrorCode::NotFound, "unknown or expired probe"))
    }
}

/// v0.3.0 `POST /drag/native/poll`: the Windows drag source's status poll.
pub(super) fn post_native_drag_poll(node: &Node, body: &[u8]) -> Handled {
    let req: tetherly_api::NativeDragRequest = parse_body_strict(body)?;
    let v = node.native_drag_view(req.drag_id, req.session);
    Ok(json(
        200,
        &tetherly_api::NativeDragStatus {
            state: v.state.to_string(),
            released: v.released,
            paths: v.paths,
        },
    ))
}

/// v0.3.0 `POST /drag/native/result`: how the native drag ended.
pub(super) fn post_native_drag_result(node: &Node, body: &[u8]) -> Handled {
    let req: tetherly_api::NativeDragRequest = parse_body_strict(body)?;
    let outcome = req.outcome.as_deref().unwrap_or("");
    if !matches!(
        outcome,
        "dropped" | "missed" | "esc" | "released" | "cancelled" | "failed"
    ) {
        return Err(error(ErrorCode::BadRequest, "unknown outcome"));
    }
    if node.native_drag_report(req.drag_id, req.session, outcome) {
        Ok(no_content())
    } else {
        Err(error(ErrorCode::NotFound, "unknown or finished drag"))
    }
}

/// `POST /transfers/client` (`Tier::Write`): send a client-selected file via
/// either inline `data_base64` (<= 16 MiB) or a `staged_rel` basename strictly
/// inside `<data_dir>/send/ui/` staged by the local desktop shell.
pub(super) async fn post_client_file_send(node: &Node, body: &[u8]) -> Handled {
    const MAX_INLINE_BYTES: usize = 16 * 1024 * 1024;
    let req: tetherly_api::ClientTransferRequest = parse_body(body)?;

    if let Some(b64) = req.data_base64.as_deref() {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64.as_bytes())
            .map_err(|_| error(ErrorCode::BadRequest, "invalid base64"))?;
        if bytes.len() > MAX_INLINE_BYTES {
            return Err(error(
                ErrorCode::PayloadTooLarge,
                "inline upload exceeds 16 MiB; use desktop file staging",
            ));
        }
        let safe_name =
            tetherly_core::sanitize_file_name(req.name.as_deref().unwrap_or("upload.bin"))
                .map_err(|e| error(ErrorCode::BadRequest, format!("invalid file name: {e}")))?;
        let target = resolve_send_target(node, req.peer.as_deref())?;
        let digest = tetherly_core::hex_sha256(&bytes);
        let size = bytes.len() as u64;
        let id = node
            .offer_and_send_bytes(&target, &safe_name, &bytes, false)
            .await
            .map_err(core_error)?;
        return Ok(json(
            200,
            &tetherly_api::FileSendReport {
                transfer_id: id,
                name: safe_name,
                size,
                peer: target.as_str().to_string(),
                sha256: Some(digest),
            },
        ));
    }

    let Some(rel) = req
        .staged_rel
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(error(
            ErrorCode::BadRequest,
            "either data_base64 or staged_rel must be provided",
        ));
    };
    if rel.contains('/') || rel.contains('\\') || rel == "." || rel == ".." {
        return Err(error(
            ErrorCode::BadRequest,
            "staged_rel must be a safe basename inside send/ui",
        ));
    }
    let rel_path = std::path::Path::new(rel);
    let mut comps = rel_path.components();
    let single =
        matches!(comps.next(), Some(std::path::Component::Normal(_))) && comps.next().is_none();
    if rel_path.is_absolute() || !single {
        return Err(error(
            ErrorCode::BadRequest,
            "staged_rel must be a safe basename inside send/ui",
        ));
    }
    let ui_dir = crate::store::send_staging_dir(node.data_dir()).join("ui");
    let canonical_ui = std::fs::canonicalize(&ui_dir)
        .map_err(|_| error(ErrorCode::NotFound, "staged ui directory not found"))?;
    let candidate = canonical_ui.join(rel_path);
    let sym = std::fs::symlink_metadata(&candidate)
        .map_err(|_| error(ErrorCode::NotFound, "staged file not found"))?;
    if sym.file_type().is_symlink() || !sym.is_file() {
        return Err(error(
            ErrorCode::BadRequest,
            "staged source must be a regular non-symlink file",
        ));
    }
    let canonical = std::fs::canonicalize(&candidate)
        .map_err(|_| error(ErrorCode::NotFound, "staged file not readable"))?;
    if !canonical.starts_with(&canonical_ui) || canonical == canonical_ui {
        return Err(error(
            ErrorCode::Forbidden,
            "staged file escaped send/ui directory",
        ));
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT,
        };
        let f = std::fs::File::open(&canonical)
            .map_err(|_| error(ErrorCode::NotFound, "staged file not readable"))?;
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe { GetFileInformationByHandle(f.as_raw_handle() as *mut _, &mut info) };
        if ok == 0
            || (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            || info.nNumberOfLinks != 1
        {
            return Err(error(
                ErrorCode::Forbidden,
                "refusing hardlinked or reparse-point staged file",
            ));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let f = std::fs::File::open(&canonical)
            .map_err(|_| error(ErrorCode::NotFound, "staged file not readable"))?;
        let meta = f
            .metadata()
            .map_err(|_| error(ErrorCode::NotFound, "staged file not readable"))?;
        if meta.nlink() != 1 {
            return Err(error(
                ErrorCode::Forbidden,
                "refusing hardlinked staged file",
            ));
        }
    }
    let display_name = req.name.clone().unwrap_or_else(|| {
        canonical
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("upload.bin")
            .to_string()
    });
    let safe_name = tetherly_core::sanitize_file_name(&display_name)
        .map_err(|e| error(ErrorCode::BadRequest, format!("invalid file name: {e}")))?;
    let target = resolve_send_target(node, req.peer.as_deref())?;
    let size = std::fs::metadata(&canonical).map(|m| m.len()).unwrap_or(0);
    let id = node
        .offer_and_send_file(&target, &canonical, Some(&safe_name))
        .await
        .map_err(core_error)?;
    Ok(json(
        200,
        &tetherly_api::FileSendReport {
            transfer_id: id,
            name: safe_name,
            size,
            peer: target.as_str().to_string(),
            sha256: None,
        },
    ))
}

/// `POST /transfers`: one file to one peer (legacy `/api/file/send`).
pub(super) async fn post_file_send(node: &Node, body: &[u8]) -> Handled {
    let req: tetherly_api::FileSendRequest = parse_body(body)?;
    let target = resolve_send_target(node, req.peer.as_deref())?;
    let name = req.name.clone();
    match decode_send_data(node, &req.path, &req.data_base64)? {
        SendSource::Path(p) => {
            let id = node
                .offer_and_send_file(&target, &p, name.as_deref())
                .await
                .map_err(core_error)?;
            let fname = name.unwrap_or_else(|| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file.bin")
                    .to_string()
            });
            let safe = tetherly_core::sanitize_file_name(&fname)
                .map_err(|e| error(ErrorCode::BadRequest, format!("invalid file name: {e}")))?;
            let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            Ok(json(
                200,
                &tetherly_api::FileSendReport {
                    transfer_id: id,
                    name: safe,
                    size,
                    peer: target.as_str().to_string(),
                    sha256: None,
                },
            ))
        }
        SendSource::Bytes(bytes) => {
            let digest = tetherly_core::hex_sha256(&bytes);
            let size = bytes.len() as u64;
            let safe_name =
                tetherly_core::sanitize_file_name(name.as_deref().unwrap_or("upload.bin"))
                    .map_err(|e| error(ErrorCode::BadRequest, format!("invalid file name: {e}")))?;
            let id = node
                .offer_and_send_bytes(&target, &safe_name, &bytes, false)
                .await
                .map_err(core_error)?;
            Ok(json(
                200,
                &tetherly_api::FileSendReport {
                    transfer_id: id,
                    name: safe_name,
                    size,
                    peer: target.as_str().to_string(),
                    sha256: Some(digest),
                },
            ))
        }
    }
}

/// `POST /transfers/multi`: one file fanned out to a selector (legacy
/// `/api/file/send-multi`; selector axes fold exactly one target set).
pub(super) async fn post_file_send_multi(node: &Node, body: &[u8]) -> Handled {
    let req: tetherly_api::FileSendMultiRequest = parse_body(body)?;
    let selector = crate::store::TargetSelector::from_query(
        req.peer.as_deref(),
        req.tag.as_deref(),
        req.group.as_deref(),
        req.device_type.as_deref(),
        req.all.unwrap_or(false),
    )
    .map_err(|e| error(ErrorCode::BadRequest, e))?;
    let name = req.name.clone();
    let rep = match decode_send_data(node, &req.path, &req.data_base64)? {
        SendSource::Path(p) => node
            .offer_and_send_file_multi(&selector, &p, name.as_deref())
            .await
            .map_err(core_error)?,
        SendSource::Bytes(bytes) => {
            let fname = name.as_deref().unwrap_or("uploaded_file");
            node.offer_and_send_bytes_multi(&selector, fname, &bytes)
                .await
                .map_err(core_error)?
        }
    };
    Ok(json(200, &crate::apiv1::model::file_dispatch(rep)))
}

/// `POST /transfers/batch`: many files to one peer (legacy
/// `/api/file/send-batch`).
pub(super) async fn post_file_send_batch(node: &Node, body: &[u8]) -> Handled {
    let req: tetherly_api::FileBatchRequest = parse_body(body)?;
    let target = resolve_send_target(node, req.peer.as_deref())?;
    let mut all_items: Vec<crate::runtime::BatchSendItem> = req
        .items
        .into_iter()
        .map(|i| crate::runtime::BatchSendItem {
            path: i.path,
            name: i.name,
            data_base64: i.data_base64,
        })
        .collect();
    for p in req.paths {
        all_items.push(crate::runtime::BatchSendItem {
            path: Some(p),
            name: None,
            data_base64: None,
        });
    }
    if all_items.is_empty() {
        return Err(error(
            ErrorCode::BadRequest,
            "no files specified in paths or items",
        ));
    }
    let rep = node
        .send_batch_items(&target, all_items)
        .await
        .map_err(core_error)?;
    Ok(json(200, &crate::apiv1::model::file_batch(rep)))
}

/// `POST /outbox/{id}/resend`: re-offer a sent file from the outbox ring.
pub(super) async fn post_outbox_resend(node: &Node, id: &str) -> Handled {
    let rep = node.resend_outbox_file(id).await.map_err(core_error)?;
    Ok(json(200, &crate::apiv1::model::outbox_resend(rep)))
}

/// `PATCH /policy/auto-accept`: partial policy update; omitted fields stay
/// untouched, JSON `null` on `max_file_size` lifts the size cap.
pub(super) fn patch_auto_accept_policy(node: &Node, body: &[u8]) -> Handled {
    let patch: tetherly_api::AutoAcceptPolicyPatch = parse_body(body)?;
    if patch.enabled.is_none()
        && patch.allowed_groups.is_none()
        && patch.allowed_tags.is_none()
        && patch.allowed_types.is_none()
        && matches!(patch.max_file_size, tetherly_api::Patch::Leave)
    {
        return Err(error(ErrorCode::BadRequest, "patch sets no field"));
    }
    let mut policy = node.auto_accept_policy();
    if let Some(en) = patch.enabled {
        policy.enabled = en;
    }
    if let Some(groups) = patch.allowed_groups {
        policy.allowed_groups = groups;
    }
    if let Some(tags) = patch.allowed_tags {
        policy.allowed_tags = tags;
    }
    if let Some(types) = patch.allowed_types {
        let mut dtypes = Vec::new();
        for t in types {
            match t.parse::<crate::store::DeviceType>() {
                Ok(dt) => dtypes.push(dt),
                Err(e) => {
                    return Err(error(
                        ErrorCode::BadRequest,
                        format!("invalid device type '{t}': {e}"),
                    ));
                }
            }
        }
        policy.allowed_types = dtypes;
    }
    match patch.max_file_size {
        tetherly_api::Patch::Set(sz) => policy.max_file_size = Some(sz),
        tetherly_api::Patch::Clear => policy.max_file_size = None,
        tetherly_api::Patch::Leave => {}
    }
    node.set_auto_accept_policy(policy).map_err(core_error)?;
    Ok(json(200, &crate::apiv1::model::auto_accept_policy(node)))
}

/// `GET /inbox/{name}/content`: the raw file bytes with the sniffed mime
/// type (§162b, legacy `/api/file/inbox/download` route shape).
pub(super) fn get_inbox_content(node: &Node, name: &str) -> Handled {
    match node.open_inbox_download(name) {
        Ok(download) => {
            let safe_name: String = download
                .name
                .chars()
                .map(|c| {
                    if matches!(c, '"' | '\\' | '/' | '\r' | '\n') || c.is_control() {
                        '_'
                    } else {
                        c
                    }
                })
                .collect();
            Ok(
                UiResponse::from_file(200, download.mime, download.file, download.size)
                    .with_header(
                        "Content-Disposition",
                        format!("attachment; filename=\"{safe_name}\""),
                    ),
            )
        }
        Err(e) => Err(core_error(e)),
    }
}
