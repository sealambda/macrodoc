// SPDX-License-Identifier: MPL-2.0

//! Encrypted `trees.sqlite` spine cache (`git_cache/<target_uuid>/trees.sqlite`), date-sharded
//! `inbox/YYYY/MM/YYYY-MM-DD_<slug>_<sha256_8>.pdf` tree reconstruction with strict `"40000"` mode +
//! trailing-`'/'` `gix_object::Tree` sorting, and `(last_known_head_oid..remote_head_oid]` ancestry
//! `upload_uncertain` reconciliation.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use gix_actor::Signature;
use gix_hash::{Kind as HashKind, ObjectId};
use gix_object::tree::{Entry, EntryKind, EntryMode};
use gix_object::{Commit, CommitRef, Tree, TreeRef, WriteTo};
use macrodoc_vault::open_sqlcipher_connection;
use macrodoc_vault::rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use macrodoc_imaging::{Sha256Digest, sanitize_git_relpath};

use super::GitSyncError;
use super::pack_stream::{GitPackObjType, try_compute_git_object_id};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct InboxLayoutConfig {
    /// Default `false` -> `inbox/YYYY/MM/YYYY-MM-DD_<slug>_<sha256_8>.pdf`.
    /// Opt-in `true` -> flat `inbox/YYYY-MM-DD_<slug>_<sha256_8>.pdf` for mover queues.
    pub flat_inbox: bool,
    pub emit_json_sidecar: bool,
    pub emit_markdown_sidecar: bool,
}

impl InboxLayoutConfig {
    /// Formats and validates a deterministic inbox path via `sanitize_git_relpath` (`§6.2(3)`).
    pub fn deterministic_pdf_relpath(
        self,
        doc_date_iso: &str,
        slug: &str,
        pdf_sha256: &Sha256Digest,
    ) -> Result<String, GitSyncError> {
        let mut date_parts = doc_date_iso.split('-');
        let yyyy = date_parts.next().unwrap_or("2026");
        let mm = date_parts.next().unwrap_or("01");
        let clean_slug: String = slug
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let clean_slug = clean_slug.trim_matches('-');
        let final_slug = if clean_slug.is_empty() {
            "scan"
        } else {
            clean_slug
        };
        let filename = format!(
            "{}_{}_{}.pdf",
            doc_date_iso,
            final_slug,
            pdf_sha256.short_prefix_8()
        );
        let raw = if self.flat_inbox {
            format!("inbox/{filename}")
        } else {
            format!("inbox/{yyyy}/{mm}/{filename}")
        };
        Ok(sanitize_git_relpath(&raw)?)
    }
}

/// Encrypted `git_cache/<target_uuid>/trees.sqlite` storing remote HEAD, active tree spines,
/// and cached `.gitattributes`/`.lfsconfig` blobs keyed by OID.
pub struct GitSpineCache {
    conn: Connection,
}

impl GitSpineCache {
    pub fn open(db_path: &Path, afu_key_32: &[u8; 32]) -> Result<Self, GitSyncError> {
        let conn = open_sqlcipher_connection(db_path, afu_key_32)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS repo_heads (
                repo_branch_key     TEXT PRIMARY KEY,
                last_known_head_oid TEXT NOT NULL,
                updated_at_ms       INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE IF NOT EXISTS cached_trees (
                tree_oid            TEXT PRIMARY KEY,
                tree_path           TEXT NOT NULL,
                raw_tree_bytes      BLOB NOT NULL,
                last_active_ym      TEXT NOT NULL
            ) STRICT;
            CREATE TABLE IF NOT EXISTS cached_config_blobs (
                blob_oid            TEXT PRIMARY KEY,
                relpath             TEXT NOT NULL,
                content             BLOB NOT NULL
            ) STRICT;",
        )?;
        Ok(Self { conn })
    }

    pub fn get_last_known_head(
        &self,
        repo_branch_key: &str,
        hash_kind: HashKind,
    ) -> Result<Option<ObjectId>, GitSyncError> {
        let hex: Option<String> = self
            .conn
            .query_row(
                "SELECT last_known_head_oid FROM repo_heads WHERE repo_branch_key = ?1",
                params![repo_branch_key],
                |r| r.get(0),
            )
            .optional()?;
        match hex {
            Some(s) => {
                let oid = ObjectId::from_hex(s.as_bytes())
                    .map_err(|e| GitSyncError::InvalidPack(e.to_string()))?;
                if oid.kind() == hash_kind {
                    Ok(Some(oid))
                } else {
                    Ok(None)
                }
            }
            None => Ok(None),
        }
    }

    pub fn set_last_known_head(
        &mut self,
        repo_branch_key: &str,
        head_oid: &ObjectId,
        now_ms: i64,
    ) -> Result<(), GitSyncError> {
        self.conn.execute(
            "INSERT INTO repo_heads (repo_branch_key, last_known_head_oid, updated_at_ms)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(repo_branch_key) DO UPDATE SET
                last_known_head_oid = excluded.last_known_head_oid,
                updated_at_ms = excluded.updated_at_ms",
            params![repo_branch_key, head_oid.to_hex().to_string(), now_ms],
        )?;
        Ok(())
    }

    pub fn put_tree(
        &self,
        oid: &ObjectId,
        tree_path: &str,
        raw_bytes: &[u8],
        ym: &str,
    ) -> Result<(), GitSyncError> {
        self.conn.execute(
            "INSERT OR REPLACE INTO cached_trees (tree_oid, tree_path, raw_tree_bytes, last_active_ym)
             VALUES (?1, ?2, ?3, ?4)",
            params![oid.to_hex().to_string(), tree_path, raw_bytes, ym],
        )?;
        Ok(())
    }

    pub fn get_tree(&self, oid: &ObjectId) -> Result<Option<Vec<u8>>, GitSyncError> {
        Ok(self
            .conn
            .query_row(
                "SELECT raw_tree_bytes FROM cached_trees WHERE tree_oid = ?1",
                params![oid.to_hex().to_string()],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn put_config_blob(
        &self,
        oid: &ObjectId,
        relpath: &str,
        content: &[u8],
    ) -> Result<(), GitSyncError> {
        self.conn.execute(
            "INSERT OR REPLACE INTO cached_config_blobs (blob_oid, relpath, content)
             VALUES (?1, ?2, ?3)",
            params![oid.to_hex().to_string(), relpath, content],
        )?;
        Ok(())
    }

    pub fn get_config_blob(&self, oid: &ObjectId) -> Result<Option<Vec<u8>>, GitSyncError> {
        Ok(self
            .conn
            .query_row(
                "SELECT content FROM cached_config_blobs WHERE blob_oid = ?1",
                params![oid.to_hex().to_string()],
                |r| r.get(0),
            )
            .optional()?)
    }
}

#[derive(Debug, Clone)]
pub struct PendingGitFile {
    pub relpath: String,
    pub blob_oid: ObjectId,
    pub executable: bool,
}

#[derive(Debug, Clone)]
pub struct BuiltGitCommit {
    pub commit_oid: ObjectId,
    pub commit_bytes: Vec<u8>,
    pub root_tree_oid: ObjectId,
    /// Newly created `Tree` objects (`(oid, raw_bytes)`) ordered bottom-up.
    pub new_trees: Vec<(ObjectId, Vec<u8>)>,
}

/// Commit author, timestamp, and message metadata for `build_rebased_inbox_commit`.
#[derive(Debug, Clone, Copy)]
pub struct CommitAuthorMeta<'a> {
    pub author_name: &'a str,
    pub author_email: &'a str,
    pub timestamp_secs: i64,
    pub message: &'a str,
}

/// Inserts `files` into the existing `base_root_tree_oid` (or empty tree when `None`),
/// preserving all existing sibling entries, enforcing `"40000"` directory mode and Git's
/// trailing-`'/'` `gix_object::Tree` sorting (`Entry::cmp`), and builds a signed-off `Commit`.
pub fn build_rebased_inbox_commit(
    hash_kind: HashKind,
    base_root_tree_oid: Option<ObjectId>,
    parent_commit_oid: Option<ObjectId>,
    existing_trees: &HashMap<ObjectId, Vec<u8>>,
    files: &[PendingGitFile],
    author: &CommitAuthorMeta<'_>,
) -> Result<BuiltGitCommit, GitSyncError> {
    // Group additions into nested tree modifications using path segments.
    let mut root_node = load_tree_node(base_root_tree_oid, hash_kind, existing_trees)?;
    for f in files {
        let clean = sanitize_git_relpath(&f.relpath)?;
        let segs: Vec<&str> = clean.split('/').collect();
        insert_into_tree_node(
            &mut root_node,
            &segs,
            f.blob_oid,
            f.executable,
            hash_kind,
            existing_trees,
        )?;
    }

    let mut new_trees = Vec::new();
    let root_tree_oid = serialize_tree_node(&root_node, hash_kind, &mut new_trees)?;

    let sig = Signature {
        name: author.author_name.into(),
        email: author.author_email.into(),
        time: gix_actor::date::Time::new(author.timestamp_secs, 0),
    };
    let mut parents: Vec<ObjectId> = Vec::new();
    if let Some(p) = parent_commit_oid {
        parents.push(p);
    }

    let commit = Commit {
        tree: root_tree_oid,
        parents: parents.into(),
        author: sig.clone(),
        committer: sig,
        encoding: None,
        message: author.message.into(),
        extra_headers: Vec::new(),
    };
    let mut commit_bytes = Vec::new();
    commit
        .write_to(&mut commit_bytes)
        .map_err(|e| GitSyncError::InvalidPack(e.to_string()))?;
    let commit_oid = try_compute_git_object_id(hash_kind, GitPackObjType::Commit, &commit_bytes)?;

    Ok(BuiltGitCommit {
        commit_oid,
        commit_bytes,
        root_tree_oid,
        new_trees,
    })
}

enum TreeSlot {
    /// Unmodified existing subtree (`oid` already on remote; do not re-emit unless dirty).
    UnloadedSubtree(ObjectId),
    LoadedSubtree(TreeNode),
    Blob {
        oid: ObjectId,
        mode: EntryMode,
    },
}

struct TreeNode {
    entries: BTreeMap<Vec<u8>, TreeSlot>,
}

fn load_tree_node(
    tree_oid: Option<ObjectId>,
    hash_kind: HashKind,
    existing_trees: &HashMap<ObjectId, Vec<u8>>,
) -> Result<TreeNode, GitSyncError> {
    let mut entries = BTreeMap::new();
    if let Some(oid) = tree_oid {
        let raw = existing_trees.get(&oid).ok_or_else(|| {
            GitSyncError::InvalidPack(format!(
                "missing tree object {oid} required for non-destructive rebase"
            ))
        })?;
        let parsed = TreeRef::from_bytes(raw, hash_kind)
            .map_err(|e| GitSyncError::InvalidPack(e.to_string()))?;
        for e in parsed.entries {
            let name = e.filename.to_vec();
            let slot = if e.mode.is_tree() {
                TreeSlot::UnloadedSubtree(e.oid.to_owned())
            } else {
                TreeSlot::Blob {
                    oid: e.oid.to_owned(),
                    mode: e.mode,
                }
            };
            entries.insert(name, slot);
        }
    }
    Ok(TreeNode { entries })
}

fn insert_into_tree_node(
    node: &mut TreeNode,
    segs: &[&str],
    blob_oid: ObjectId,
    executable: bool,
    hash_kind: HashKind,
    existing_trees: &HashMap<ObjectId, Vec<u8>>,
) -> Result<(), GitSyncError> {
    let key = segs[0].as_bytes().to_vec();
    if segs.len() == 1 {
        let kind = if executable {
            EntryKind::BlobExecutable
        } else {
            EntryKind::Blob
        };
        node.entries.insert(
            key,
            TreeSlot::Blob {
                oid: blob_oid,
                mode: EntryMode::from(kind),
            },
        );
        return Ok(());
    }

    let sub = match node.entries.remove(&key) {
        Some(TreeSlot::LoadedSubtree(t)) => t,
        Some(TreeSlot::UnloadedSubtree(oid)) => {
            load_tree_node(Some(oid), hash_kind, existing_trees)?
        }
        _ => TreeNode {
            entries: BTreeMap::new(),
        },
    };
    let mut sub_node = sub;
    insert_into_tree_node(
        &mut sub_node,
        &segs[1..],
        blob_oid,
        executable,
        hash_kind,
        existing_trees,
    )?;
    node.entries.insert(key, TreeSlot::LoadedSubtree(sub_node));
    Ok(())
}

fn serialize_tree_node(
    node: &TreeNode,
    hash_kind: HashKind,
    out_trees: &mut Vec<(ObjectId, Vec<u8>)>,
) -> Result<ObjectId, GitSyncError> {
    let mut entries = Vec::with_capacity(node.entries.len());
    for (name, slot) in &node.entries {
        match slot {
            TreeSlot::UnloadedSubtree(oid) => {
                entries.push(Entry {
                    mode: EntryMode::from(EntryKind::Tree),
                    filename: name.clone().into(),
                    oid: *oid,
                });
            }
            TreeSlot::LoadedSubtree(sub) => {
                let sub_oid = serialize_tree_node(sub, hash_kind, out_trees)?;
                entries.push(Entry {
                    mode: EntryMode::from(EntryKind::Tree),
                    filename: name.clone().into(),
                    oid: sub_oid,
                });
            }
            TreeSlot::Blob { oid, mode } => {
                entries.push(Entry {
                    mode: *mode,
                    filename: name.clone().into(),
                    oid: *oid,
                });
            }
        }
    }
    // `gix_object::tree::Entry::cmp` implements Git's strict trailing-'/' directory sort order!
    entries.sort();

    let tree = Tree { entries };
    let mut raw = Vec::new();
    tree.write_to(&mut raw)
        .map_err(|e| GitSyncError::InvalidPack(e.to_string()))?;
    let oid = try_compute_git_object_id(hash_kind, GitPackObjType::Tree, &raw)?;
    out_trees.push((oid, raw));
    Ok(oid)
}

/// Walks `(last_known_head_oid..remote_head_oid]` commit ancestry and inspects every tree
/// touched across the range to verify whether `target_blob_oid` or `target_filename` was
/// already ingested (including if a mover queue deleted it in a later commit).
pub fn check_ancestry_contains_upload(
    hash_kind: HashKind,
    commits: &HashMap<ObjectId, Vec<u8>>,
    trees: &HashMap<ObjectId, Vec<u8>>,
    last_known_head_oid: Option<ObjectId>,
    remote_head_oid: ObjectId,
    target_blob_oid: ObjectId,
    target_filename: &str,
) -> Result<bool, GitSyncError> {
    let mut queue = vec![remote_head_oid];
    let mut visited_commits = HashSet::new();
    let mut visited_trees = HashSet::new();

    while let Some(cid) = queue.pop() {
        if last_known_head_oid == Some(cid) || !visited_commits.insert(cid) {
            continue;
        }
        let Some(raw_commit) = commits.get(&cid) else {
            continue;
        };
        let parsed = CommitRef::from_bytes(raw_commit, hash_kind)
            .map_err(|e| GitSyncError::InvalidPack(e.to_string()))?;
        let root_tree = parsed.tree();
        if tree_contains_blob_or_filename(
            hash_kind,
            trees,
            root_tree,
            target_blob_oid,
            target_filename,
            &mut visited_trees,
        )? {
            return Ok(true);
        }
        for p in parsed.parents() {
            if last_known_head_oid != Some(p) {
                queue.push(p);
            }
        }
    }
    Ok(false)
}

fn tree_contains_blob_or_filename(
    hash_kind: HashKind,
    trees: &HashMap<ObjectId, Vec<u8>>,
    tree_oid: ObjectId,
    target_blob_oid: ObjectId,
    target_filename: &str,
    visited: &mut HashSet<ObjectId>,
) -> Result<bool, GitSyncError> {
    if !visited.insert(tree_oid) {
        return Ok(false);
    }
    let Some(raw) = trees.get(&tree_oid) else {
        return Ok(false);
    };
    let parsed = TreeRef::from_bytes(raw, hash_kind)
        .map_err(|e| GitSyncError::InvalidPack(e.to_string()))?;
    for e in parsed.entries {
        if e.mode.is_tree() {
            if tree_contains_blob_or_filename(
                hash_kind,
                trees,
                e.oid.to_owned(),
                target_blob_oid,
                target_filename,
                visited,
            )? {
                return Ok(true);
            }
        } else {
            if e.oid == target_blob_oid {
                return Ok(true);
            }
            if let Ok(name_str) = std::str::from_utf8(e.filename.as_ref())
                && name_str == target_filename
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Finds `.gitattributes` and `.lfsconfig` blob OIDs in the root tree (if present).
pub fn find_root_lfs_config_oids(
    hash_kind: HashKind,
    root_tree_bytes: &[u8],
) -> Result<(Option<ObjectId>, Option<ObjectId>), GitSyncError> {
    let parsed = TreeRef::from_bytes(root_tree_bytes, hash_kind)
        .map_err(|e| GitSyncError::InvalidPack(e.to_string()))?;
    let mut gitattributes = None;
    let mut lfsconfig = None;
    for e in parsed.entries {
        if !e.mode.is_tree() {
            let fname: &[u8] = e.filename.as_ref();
            if fname == b".gitattributes" {
                gitattributes = Some(e.oid.to_owned());
            } else if fname == b".lfsconfig" {
                lfsconfig = Some(e.oid.to_owned());
            }
        }
    }
    Ok((gitattributes, lfsconfig))
}
