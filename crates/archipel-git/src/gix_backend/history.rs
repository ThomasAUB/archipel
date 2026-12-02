//! History walking with `gix`.

use std::ops::ControlFlow;

use archipel_model::history::{CommitMeta, CommitText, TopologyNode, WalkOrder};
use archipel_model::ports::HistoryReader;
use archipel_model::{CancelToken, GitError, Oid, RepoPath, Timestamp};
use gix::bstr::ByteSlice;
use gix::traverse::commit::topo;

use super::{GixReader, backend, to_gix, to_oid};

/// Tips of the graph: `HEAD`, branches, remote branches and tags, the refs the
/// graph labels (backups such as `refs/original/*` would draw unlabelled lines).
fn tips(repo: &gix::Repository) -> Result<Vec<gix::ObjectId>, GitError> {
    let mut tips = Vec::new();
    if let Ok(head) = repo.head_id() {
        tips.push(head.detach());
    }
    let platform = repo.references().map_err(backend)?;
    let refs = platform
        .local_branches()
        .map_err(backend)?
        .chain(platform.remote_branches().map_err(backend)?)
        .chain(platform.tags().map_err(backend)?);
    for r in refs {
        let mut r = r.map_err(backend)?;
        let Ok(id) = r.peel_to_id() else { continue };
        // Only commits start a walk (tags may point to trees or blobs).
        if id
            .object()
            .is_ok_and(|o| o.kind == gix::object::Kind::Commit)
        {
            tips.push(id.detach());
        }
    }
    tips.sort_unstable();
    tips.dedup();
    Ok(tips)
}

impl HistoryReader for GixReader {
    fn walk_topology(
        &self,
        path: &RepoPath,
        order: WalkOrder,
        sink: &mut dyn FnMut(TopologyNode) -> ControlFlow<()>,
        cancel: &CancelToken,
    ) -> Result<(), GitError> {
        self.walk_topology_with(path, order, &[], sink, cancel)
    }

    fn walk_topology_with(
        &self,
        path: &RepoPath,
        order: WalkOrder,
        extra: &[Oid],
        sink: &mut dyn FnMut(TopologyNode) -> ControlFlow<()>,
        cancel: &CancelToken,
    ) -> Result<(), GitError> {
        let repo = self.open(path)?;
        let mut tips = tips(&repo)?;
        if !extra.is_empty() {
            for oid in extra {
                tips.push(to_gix(*oid)?);
            }
            tips.sort_unstable();
            tips.dedup();
        }
        walk_from(&repo, tips, order, sink, cancel)
    }

    fn walk_topology_from(
        &self,
        path: &RepoPath,
        order: WalkOrder,
        starts: &[Oid],
        sink: &mut dyn FnMut(TopologyNode) -> ControlFlow<()>,
        cancel: &CancelToken,
    ) -> Result<(), GitError> {
        let repo = self.open(path)?;
        let mut tips = starts
            .iter()
            .map(|o| to_gix(*o))
            .collect::<Result<Vec<_>, _>>()?;
        tips.sort_unstable();
        tips.dedup();
        walk_from(&repo, tips, order, sink, cancel)
    }

    fn commit_meta(&self, path: &RepoPath, oids: &[Oid]) -> Result<Vec<CommitMeta>, GitError> {
        let repo = self.open(path)?;
        oids.iter()
            .map(|oid| read_commit(&repo, *oid, false).map(|t| t.meta))
            .collect()
    }

    fn commit_texts(&self, path: &RepoPath, oids: &[Oid]) -> Result<Vec<CommitText>, GitError> {
        let repo = self.open(path)?;
        oids.iter()
            .map(|oid| read_commit(&repo, *oid, true))
            .collect()
    }

    fn commit_message(&self, path: &RepoPath, commit: Oid) -> Result<String, GitError> {
        let repo = self.open(path)?;
        let commit = repo.find_commit(to_gix(commit)?).map_err(backend)?;
        let decoded = commit.decode().map_err(backend)?;
        Ok(decoded.message.to_str_lossy().trim_end().to_owned())
    }

    fn is_ancestor(
        &self,
        path: &RepoPath,
        ancestor: Oid,
        descendant: Oid,
    ) -> Result<bool, GitError> {
        if ancestor == descendant {
            return Ok(true);
        }
        let repo = self.open(path)?;
        let ancestor = to_gix(ancestor)?;
        // "No merge base" is reported as an error: unrelated histories.
        let base = repo.merge_base(ancestor, to_gix(descendant)?);
        Ok(matches!(base, Ok(Some(b)) if b.detach() == ancestor))
    }
}

/// Decodes commit `oid`: its metadata, and its full message when
/// `message` (else left empty).
fn read_commit(repo: &gix::Repository, oid: Oid, message: bool) -> Result<CommitText, GitError> {
    let commit = repo.find_commit(to_gix(oid)?).map_err(backend)?;
    let decoded = commit.decode().map_err(backend)?;
    let author = decoded.author().map_err(backend)?;
    let committer = decoded.committer().map_err(backend)?;
    Ok(CommitText {
        meta: CommitMeta {
            oid,
            summary: decoded.message_summary().to_str_lossy().into_owned(),
            author_name: author.name.to_str_lossy().into_owned(),
            author_email: author.email.to_str_lossy().into_owned(),
            author_time: Timestamp(author.time().map_err(backend)?.seconds),
            commit_time: Timestamp(committer.time().map_err(backend)?.seconds),
        },
        message: if message {
            decoded.message.to_str_lossy().trim_end().to_owned()
        } else {
            String::new()
        },
    })
}

/// The topology reachable from `tips`, children before parents.
fn walk_from(
    repo: &gix::Repository,
    tips: Vec<gix::ObjectId>,
    order: WalkOrder,
    sink: &mut dyn FnMut(TopologyNode) -> ControlFlow<()>,
    cancel: &CancelToken,
) -> Result<(), GitError> {
    if tips.is_empty() {
        return Ok(());
    }
    let sorting = match order {
        WalkOrder::Topological => topo::Sorting::TopoOrder,
        WalkOrder::Date => topo::Sorting::DateOrder,
    };
    let walk = topo::Builder::from_iters(&repo.objects, tips, None::<Vec<gix::ObjectId>>)
        .sorting(sorting)
        .with_commit_graph(repo.commit_graph_if_enabled().ok().flatten())
        .build()
        .map_err(backend)?;
    for (i, info) in walk.enumerate() {
        if i % 1024 == 0 {
            cancel.check()?;
        }
        let info = info.map_err(backend)?;
        let node = TopologyNode {
            oid: to_oid(info.id)?,
            parents: info
                .parent_ids
                .iter()
                .map(to_oid)
                .collect::<Result<_, _>>()?,
        };
        if sink(node).is_break() {
            break;
        }
    }
    Ok(())
}
