use crate::git;
use crate::store::{SeenTree, Store, StoreError};
use agentbench_core::{Id, Project, Worktree};
use std::path::{Path, PathBuf};

const ICON_STEMS: [&str; 5] = ["favicon", "icon", "logo", "app-icon", "apple-touch-icon"];
const ICON_MAX_BYTES: u64 = 1_000_000;
const ICON_DEPTH: usize = 5;
const ICON_PX: u32 = 96;
const ICON_SKIP: [&str; 8] =
    ["node_modules", "target", ".git", "vendor", "dist", "build", "tests", "test"];

fn stem_rank(stem: &str, home: &str) -> Option<usize> {
    let named = !home.is_empty()
        && (stem == home
            || stem.strip_prefix(home).is_some_and(|rest| {
                rest.starts_with(['-', '_']) && rest[1..].chars().all(|c| c.is_ascii_digit())
            }));
    if named {
        return Some(ICON_STEMS.len());
    }
    ICON_STEMS.iter().position(|s| {
        stem == *s
            || stem.starts_with(&format!("{s}-"))
            || stem.starts_with(&format!("{s}_"))
            || stem.ends_with(&format!("-{s}"))
            || stem.ends_with(&format!("_{s}"))
    })
}

fn raster(svg: &[u8]) -> Option<Vec<u8>> {
    let tree = resvg::usvg::Tree::from_data(svg, &resvg::usvg::Options::default()).ok()?;
    let size = tree.size();
    let scale = ICON_PX as f32 / size.width().max(size.height()).max(1.0);
    let (w, h) = (
        (size.width() * scale).ceil().max(1.0) as u32,
        (size.height() * scale).ceil().max(1.0) as u32,
    );
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h)?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap.encode_png().ok()
}

pub fn icon(root: &Path) -> Option<(&'static str, Vec<u8>)> {
    let home = root.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_lowercase();
    let walk = ignore::WalkBuilder::new(root)
        .max_depth(Some(ICON_DEPTH))
        .follow_links(false)
        .filter_entry(|e| !ICON_SKIP.iter().any(|s| e.file_name() == *s))
        .build();
    let mut best: Option<(bool, usize, bool, usize, PathBuf, &'static str)> = None;
    for entry in walk.flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_lowercase) else {
            continue;
        };
        let Some((stem, ext)) = name.rsplit_once('.') else { continue };
        let mime = match ext {
            "png" => "image/png",
            "webp" => "image/webp",
            "jpg" | "jpeg" => "image/jpeg",
            "svg" => "image/svg+xml",
            _ => continue,
        };
        let Some(rank) = stem_rank(stem, &home) else { continue };
        if entry.metadata().map(|m| m.len() > ICON_MAX_BYTES).unwrap_or(true) {
            continue;
        }
        let depth = entry.depth();
        let vector = mime == "image/svg+xml";
        let in_named_dir = !home.is_empty()
            && path.strip_prefix(root).ok().and_then(Path::parent).is_some_and(|dirs| {
                dirs.components().any(|c| c.as_os_str().to_string_lossy().to_lowercase() == home)
            });
        let key = (!in_named_dir, depth, vector, rank);
        if best
            .as_ref()
            .is_none_or(|(n, d, v, r, p, _)| (key, path) < ((*n, *d, *v, *r), p.as_path()))
        {
            best = Some((key.0, depth, vector, rank, path.to_path_buf(), mime));
        }
    }
    let (_, _, _, _, path, mime) = best?;
    let bytes = std::fs::read(path).ok()?;
    if mime == "image/svg+xml" {
        return raster(&bytes).map(|png| ("image/png", png));
    }
    Some((mime, bytes))
}

fn err(e: String) -> StoreError {
    StoreError(e)
}

fn expand(path: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        Err(_) => path.to_path_buf(),
    }
}

fn canonical(path: &Path) -> Result<PathBuf, StoreError> {
    let expanded = expand(path);
    dunce::canonicalize(&expanded).map_err(|e| StoreError(format!("{}: {e}", path.display())))
}

fn seen(trees: &[git::Tree], main: &Path) -> Vec<SeenTree> {
    trees
        .iter()
        .filter(|t| !t.bare)
        .map(|t| SeenTree {
            path: t.path.to_string_lossy().into_owned(),
            branch: t.branch.clone(),
            head: t.head.clone(),
            main: git::same_dir(&t.path, main),
        })
        .collect()
}

pub fn add_folder(store: &Store, path: &Path, name: Option<&str>) -> Result<Project, StoreError> {
    let dir = canonical(path)?;
    if !dir.is_dir() {
        return Err(StoreError(format!("{} is not a folder", dir.display())));
    }
    let dir_path = dir.to_string_lossy().into_owned();
    if let Some(existing) = store.project_by_path(&dir_path)? {
        return Err(StoreError(format!("{} is already the project {}", dir_path, existing.name)));
    }
    let name = name
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .or_else(|| dir.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "folder".into());
    store.add_folder(&name, &dir_path)
}

pub fn add(
    store: &Store,
    path: &Path,
    name: Option<&str>,
    create: bool,
) -> Result<Project, StoreError> {
    if create {
        let dir = expand(path);
        if dir.exists() && !dir.is_dir() {
            return Err(StoreError(format!("{} is not a folder", dir.display())));
        }
        if git::main_worktree(&dir).is_err() {
            git::init(&dir).map_err(err)?;
        }
    }
    let dir = canonical(path)?;
    let main = git::main_worktree(&dir)
        .map_err(|e| StoreError(format!("{} is not a git repo: {e}", dir.display())))?;
    let main_path = main.path.to_string_lossy().into_owned();
    if let Some(existing) = store.project_by_path(&main_path)? {
        return Err(StoreError(format!("{} is already the project {}", main_path, existing.name)));
    }
    let remote = git::remote_url(&main.path);
    let name = name
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| git::repo_name(&main.path, remote.as_deref()));
    let project =
        store.add_project(&name, &main_path, main.branch.as_deref(), remote.as_deref())?;
    sync(store, project.id, None)?;
    store.project(project.id)
}

/// Make sure the home project exists, pointing at the user's home folder. A folder that is
/// already a project in its own right is left as it is and gets no home project.
pub fn ensure_home(store: &Store, dir: &Path) -> Result<Project, StoreError> {
    if let Some(p) = store.home_project()? {
        return Ok(p);
    }
    let dir = dunce::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if store.project_by_path(&dir.to_string_lossy())?.is_some() {
        return Err(StoreError(format!("{} is already a project", dir.display())));
    }
    store.add_home("chats", &dir.to_string_lossy())
}

pub fn ensure_supervisor(store: &Store, dir: &Path) -> Result<Project, StoreError> {
    if let Some(p) = store.supervisor_project()? {
        return Ok(p);
    }
    std::fs::create_dir_all(dir).map_err(|e| StoreError(format!("{}: {e}", dir.display())))?;
    store.add_supervisor("supervisor", &dir.to_string_lossy())
}

pub fn sync(store: &Store, project_id: Id, created: Option<&Path>) -> Result<bool, StoreError> {
    let project = store.project(project_id)?;
    if !project.has_worktrees() {
        return Ok(false);
    }
    let main = PathBuf::from(&project.path);
    let trees = git::worktrees(&main).map_err(err)?;
    let created = created.map(|p| p.to_string_lossy().into_owned());
    let seen = seen(&trees, &main);
    let mut changed = store.sync_worktrees(project_id, &seen, created.as_deref())?;
    changed |= revive_renamed(store, project_id, &seen)?;
    Ok(changed)
}

fn same_place(a: &str, b: &Path) -> bool {
    dunce::canonicalize(a).is_ok_and(|a| a == b)
}

fn revive_renamed(store: &Store, project_id: Id, seen: &[SeenTree]) -> Result<bool, StoreError> {
    let mut changed = false;
    let live_of = |dir: &Path| -> Option<String> {
        let real = dunce::canonicalize(dir).ok()?;
        let root = git::toplevel(&real).ok().and_then(|t| dunce::canonicalize(t).ok());
        seen.iter()
            .find(|t| same_place(&t.path, &real) || root.as_deref().is_some_and(|r| same_place(&t.path, r)))
            .map(|t| t.path.clone())
    };
    for dead in store.worktrees(Some(project_id))?.into_iter().filter(|w| w.missing && w.node == 0) {
        let Some(target) = live_of(Path::new(&dead.path)) else { continue };
        let Some(live) = store.worktrees(Some(project_id))?.into_iter().find(|w| w.path == target) else {
            continue;
        };
        tracing::info!("worktree {} now lives at {}, its sessions move there", dead.path, live.path);
        store.repoint_worktree(dead.id, live.id)?;
        changed = true;
    }
    let project = store.project(project_id)?;
    if let Some(main) = seen.iter().find(|t| t.main)
        && project.path != main.path
        && Path::new(&project.path).exists()
        && live_of(Path::new(&project.path)).as_deref() == Some(main.path.as_str())
    {
        tracing::info!("project {} path {} now resolves to {}, updating it", project.name, project.path, main.path);
        store.move_project_path(project_id, &main.path)?;
        changed = true;
    }
    Ok(changed)
}

pub fn set_path(store: &Store, project_id: Id, path: &str, root: &Path) -> Result<Project, StoreError> {
    let project = store.project(project_id)?;
    if project.builtin() {
        return Err(StoreError("a built in project has no path to change".into()));
    }
    let asked = expand(Path::new(path.trim()));
    if asked.as_os_str().is_empty() || asked.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err(StoreError(format!("{path:?} is not a usable path")));
    }
    let dir = dunce::canonicalize(&asked).map_err(|e| StoreError(format!("{}: {e}", asked.display())))?;
    let root = dunce::canonicalize(root).map_err(|e| StoreError(format!("{}: {e}", root.display())))?;
    if !dir.starts_with(&root) {
        return Err(StoreError(format!("{} is outside {}", dir.display(), root.display())));
    }
    if !dir.is_dir() {
        return Err(StoreError(format!("{} is not a folder", dir.display())));
    }
    let target = if project.has_worktrees() {
        git::main_worktree(&dir)
            .map_err(|e| StoreError(format!("{} is not a git repo: {e}", dir.display())))?
            .path
    } else {
        dir
    };
    let target = dunce::canonicalize(&target).unwrap_or(target);
    if !target.starts_with(&root) {
        return Err(StoreError(format!("{} is outside {}", target.display(), root.display())));
    }
    store.move_project_path(project_id, &target.to_string_lossy())?;
    sync(store, project_id, None)?;
    store.project(project_id)
}

pub fn sync_all(store: &Store) -> Result<bool, StoreError> {
    let mut changed = false;
    for p in store.projects()? {
        match sync(store, p.id, None) {
            Ok(c) => changed |= c,
            Err(e) => tracing::warn!("could not read the worktrees of {}: {e}", p.name),
        }
    }
    Ok(changed)
}

pub fn add_worktree(
    store: &Store,
    project_id: Id,
    branch: &str,
    base: Option<&str>,
) -> Result<Worktree, StoreError> {
    let project = store.project(project_id)?;
    if !project.has_worktrees() {
        return Err(StoreError("that folder is not a git repo, so it has no worktrees".into()));
    }
    let main = PathBuf::from(&project.path);
    let branch = branch.trim();
    if !git::valid_branch(&main, branch) {
        return Err(StoreError(format!("{branch:?} is not a usable branch name")));
    }
    let asked = base.map(str::trim).filter(|b| !b.is_empty());
    let start = git::start_base(&main, project.default_branch.as_deref(), asked);
    let label = start.as_deref().map(|b| git::base_label(&main, b));
    let existed = git::branch_exists(&main, branch);
    let path = git::add_worktree_on(&main, branch, project.default_branch.as_deref(), asked).map_err(err)?;
    let path = canonical(&path)?;
    sync(store, project_id, Some(&path))?;
    let made = store
        .worktrees(Some(project_id))?
        .into_iter()
        .find(|w| Path::new(&w.path) == path)
        .ok_or_else(|| StoreError(format!("git made {} but does not list it", path.display())))?;
    if !existed
        && made.base.is_none()
        && let Some(label) = label
    {
        store.set_worktree_base(made.id, &label)?;
        return store.worktree(made.id);
    }
    Ok(made)
}

#[derive(Default)]
pub struct Tidied {
    pub removed: Option<String>,
    pub branch_deleted: bool,
    pub branch_kept: Option<String>,
    pub kept: Option<String>,
    pub issue: Option<Id>,
}

pub fn tidy_worktree(
    store: &Store,
    worktree_id: Id,
    force: bool,
    own: Option<Id>,
) -> Result<Tidied, StoreError> {
    let w = store.worktree(worktree_id)?;
    if w.main {
        return Err(StoreError(
            "that is the main worktree, the project itself; it cannot be removed".into(),
        ));
    }
    if own == Some(w.id) {
        return Err(StoreError(
            "this session works in it; close it from another worktree".into(),
        ));
    }
    let others = store.sessions()?.into_iter().filter(|s| s.worktree_id == w.id).count();
    if others > 0 {
        let kept = format!("{others} other session(s) remain in {}", w.path);
        return Ok(Tidied { kept: Some(kept), ..Default::default() });
    }
    let path = Path::new(&w.path);
    let keep = |why: String| {
        let closed = crate::branches::after_close(store, &w, Some(&why));
        Ok(Tidied { kept: Some(why), branch_kept: closed.kept, issue: closed.issue, ..Default::default() })
    };
    if !force && (path.exists() || w.node != 0) {
        match git::is_dirty(path) {
            Ok(false) => {}
            Ok(true) => return keep(format!("uncommitted changes in {}: {}", w.path, git::dirty_files(path, 5).join(", "))),
            Err(e) => return keep(format!("{} could not be checked for uncommitted changes: {e}", w.path)),
        }
    }
    match remove_worktree(store, w.id, force) {
        Ok(closed) => Ok(Tidied {
            removed: Some(w.path.clone()),
            branch_deleted: closed.deleted,
            branch_kept: closed.kept,
            kept: None,
            issue: closed.issue,
        }),
        Err(e) => keep(format!("{} could not be removed: {}", w.path, e.0)),
    }
}

pub fn remove_worktree(store: &Store, worktree_id: Id, force: bool) -> Result<crate::branches::Closed, StoreError> {
    let mut w = store.worktree(worktree_id)?;
    if w.main {
        return Err(StoreError("the main worktree is the project itself".into()));
    }
    let project = store.project(w.project_id)?;
    let path = PathBuf::from(&w.path);
    let path = path.as_path();
    if w.node != 0 {
        let host = crate::node_git::remote(path).ok_or_else(|| StoreError(format!("node {} is offline", w.node)))?;
        if !force && git::is_dirty(path).map_err(err)? {
            return Err(StoreError(format!("{} has uncommitted changes", w.label())));
        }
        w = crate::branches::secure(store, &w).map_err(err)?;
        crate::node_git::remove_worktree(&host, path, force).map_err(err)?;
        crate::node_git::unroute(path);
        store.place_worktree(&w.path, None)?;
    } else if path.exists() {
        if !force && git::is_dirty(path).map_err(err)? {
            return Err(StoreError(format!("{} has uncommitted changes", w.label())));
        }
        w = crate::branches::secure(store, &w).map_err(err)?;
        git::remove_worktree(Path::new(&project.path), path, force).map_err(err)?;
    }
    store.forget_worktree(worktree_id)?;
    sync(store, w.project_id, None)?;
    crate::target_dirs::release(store, &w, &crate::target_dirs::Ctx::system(store));
    Ok(crate::branches::after_close(store, &w, None))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_repo_logo_is_found_by_name_and_place() {
        let dir = tempfile::tempdir().unwrap();
        let w = |p: &str, c: &[u8]| {
            let f = dir.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, c).unwrap();
        };
        assert!(super::icon(dir.path()).is_none());
        w("ui/public/logo.png", b"logo");
        assert_eq!(super::icon(dir.path()).unwrap(), ("image/png", b"logo".to_vec()));
        w("node_modules/pkg/favicon.png", b"dep");
        assert_eq!(
            super::icon(dir.path()).unwrap().1,
            b"logo".to_vec(),
            "dependencies are skipped"
        );
        w("public/Favicon.PNG", b"fav");
        assert_eq!(super::icon(dir.path()).unwrap().1, b"fav".to_vec(), "the shallower file wins");
        w("icon.jpg", b"top");
        assert_eq!(super::icon(dir.path()).unwrap(), ("image/jpeg", b"top".to_vec()));
        w("favicon.webp", b"webp");
        assert_eq!(super::icon(dir.path()).unwrap().1, b"webp".to_vec(), "favicon beats icon");
        w("notes.png", b"x");
    }

    #[test]
    fn a_folder_named_after_the_project_beats_its_siblings() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("snort");
        for app in ["iris", "nostr", "snort"] {
            let dir = root.join("packages/app/public").join(app);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("favicon.png"), app.as_bytes()).unwrap();
        }
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/logo.png"), b"shallow").unwrap();
        assert_eq!(super::icon(&root).unwrap().1, b"snort".to_vec());
    }

    #[test]
    fn a_file_named_after_the_project_folder_is_its_logo() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("bench-suite");
        std::fs::create_dir_all(root.join("assets")).unwrap();
        std::fs::write(root.join("assets/bench-suite-256.png"), b"mine").unwrap();
        std::fs::write(root.join("assets/other-256.png"), b"no").unwrap();
        assert_eq!(super::icon(&root).unwrap().1, b"mine".to_vec());
    }

    #[test]
    fn an_svg_logo_is_drawn_to_a_png() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("favicon.svg"),
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></svg>"#,
        )
        .unwrap();
        let (mime, bytes) = super::icon(dir.path()).unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(&bytes[1..4], b"PNG");
    }

    use super::*;
    use crate::git::testing::repo;

    #[test]
    fn a_repo_becomes_a_project_with_its_worktrees() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("snort");
        repo(&main);
        let side = git::add_worktree(&main, "existing", None).unwrap();

        let s = Store::memory().unwrap();
        let p = add(&s, &side, None, false).unwrap();
        assert_eq!(p.name, "snort", "added from inside a worktree, still names the repo");
        assert_eq!(Path::new(&p.path), dunce::canonicalize(&main).unwrap());
        assert_eq!(p.branch.as_deref(), Some("main"));
        let trees = s.worktrees(Some(p.id)).unwrap();
        assert_eq!(trees.len(), 2);
        assert!(trees[0].main);
        assert!(!trees[1].owned, "an agent-made tree is adopted, not owned");
        assert!(add(&s, &main, None, false).is_err(), "the same repo twice");
    }

    #[test]
    fn the_home_project_is_made_once_and_is_not_a_repo() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::memory().unwrap();
        let home = ensure_home(&s, dir.path()).unwrap();
        assert!(home.home);
        assert_eq!(home.name, "chats");
        assert_eq!(ensure_home(&s, dir.path()).unwrap().id, home.id, "made once");
        let tree = s.main_worktree(home.id).unwrap();
        assert_eq!(Path::new(&tree.path), dunce::canonicalize(dir.path()).unwrap());

        assert!(!sync(&s, home.id, None).unwrap(), "never scanned for worktrees");
        assert_eq!(s.worktrees(Some(home.id)).unwrap().len(), 1);
        assert!(add_worktree(&s, home.id, "x", None).is_err());
        assert!(s.delete_project(home.id).is_err(), "built in");

        let repo_dir = dir.path().join("r");
        repo(&repo_dir);
        add(&s, &repo_dir, None, false).unwrap();
        let names: Vec<_> = s.projects().unwrap().into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["chats", "r"], "the chats card is listed first");
    }

    #[test]
    fn the_supervisor_project_is_made_once_and_is_not_a_repo() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("supervisor");
        let s = Store::memory().unwrap();
        let sup = ensure_supervisor(&s, &folder).unwrap();
        assert!(sup.supervisor && !sup.home);
        assert!(folder.is_dir());
        assert_eq!(ensure_supervisor(&s, &folder).unwrap().id, sup.id, "made once");
        assert!(!sync(&s, sup.id, None).unwrap());
        assert!(add_worktree(&s, sup.id, "x", None).is_err());
        assert!(s.delete_project(sup.id).is_err(), "built in");
        let home = ensure_home(&s, dir.path()).unwrap();
        let names: Vec<_> = s.projects().unwrap().into_iter().map(|p| p.name).collect();
        assert_eq!(names, [home.name, "supervisor".to_string()]);
    }

    #[test]
    fn a_home_folder_that_is_a_project_already_gets_no_home_project() {
        let dir = tempfile::tempdir().unwrap();
        repo(dir.path());
        let s = Store::memory().unwrap();
        add(&s, dir.path(), None, false).unwrap();
        assert!(ensure_home(&s, dir.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_home_folder_that_is_a_project_gets_no_home_project() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        repo(&real);
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let s = Store::memory().unwrap();
        add(&s, &real, None, false).unwrap();
        assert!(ensure_home(&s, &link).is_err());
    }

    fn tree_digest(root: &Path) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).unwrap().flatten() {
                let p = e.path();
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                if p.is_dir() {
                    out.push((rel, Vec::new()));
                    stack.push(p);
                } else {
                    out.push((rel, std::fs::read(&p).unwrap()));
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn a_plain_folder_is_a_project_with_no_worktrees_and_stays_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("internal");
        std::fs::create_dir_all(folder.join("src")).unwrap();
        std::fs::write(folder.join("src").join("a.txt"), "secret\r\n").unwrap();
        let before = tree_digest(&folder);
        let s = Store::memory().unwrap();
        let p = add_folder(&s, &folder, None).unwrap();
        assert!(p.folder && !p.builtin() && !p.has_worktrees());
        assert_eq!(p.name, "internal");
        assert!(add_folder(&s, &folder, None).is_err(), "the same folder twice");
        assert!(!sync(&s, p.id, None).unwrap());
        assert!(add_worktree(&s, p.id, "x", None).is_err());
        let trees = s.worktrees(Some(p.id)).unwrap();
        assert_eq!(trees.len(), 1);
        assert!(trees[0].main);
        assert_eq!(Path::new(&trees[0].path), dunce::canonicalize(&folder).unwrap());
        assert!(!folder.join(".git").exists());
        assert_eq!(tree_digest(&folder), before, "nothing was written into the folder");

        let repo_dir = dir.path().join("r");
        repo(&repo_dir);
        let r = add(&s, &repo_dir, None, false).unwrap();
        assert!(!r.folder && r.has_worktrees());
    }

    #[test]
    fn an_old_project_without_the_folder_field_reads_as_a_repo() {
        let json = r#"{"id":1,"name":"a","path":"/a","branch":null,"remote":null,"created_at":0}"#;
        let p: Project = serde_json::from_str(json).unwrap();
        assert!(!p.folder && p.has_worktrees());
        let new: agentbench_core::NewProject = serde_json::from_str(r#"{"path":"/a"}"#).unwrap();
        assert!(!new.folder);
    }

    #[test]
    fn a_plain_folder_is_not_a_project() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::memory().unwrap();
        let e = add(&s, dir.path(), None, false).unwrap_err();
        assert!(e.0.contains("not a git repo"), "{e}");
    }

    #[test]
    fn a_new_folder_can_be_made_into_a_project() {
        let dir = tempfile::tempdir().unwrap();
        let fresh = dir.path().join("deep").join("idea");
        let s = Store::memory().unwrap();
        assert!(add(&s, &fresh, None, false).is_err(), "missing folders are not made unasked");
        assert!(!fresh.exists());

        let p = add(&s, &fresh, None, true).unwrap();
        assert_eq!(p.name, "idea");
        assert!(fresh.join(".git").exists());
        let w = add_worktree(&s, p.id, "first", None).unwrap();
        assert!(Path::new(&w.path).is_dir(), "the empty commit lets worktrees branch off");

        let again = dir.path().join("again");
        repo(&again);
        assert!(add(&s, &again, None, true).is_ok(), "an existing repo is left as it is");
    }

    #[test]
    fn a_project_whose_recorded_branch_follows_an_old_checkout_still_starts_from_main() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        let bare = dir.path().join("origin.git");
        repo(&main);
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C").arg(&main)
                .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
                .args(args).output().unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        run(&["branch", "old"]);
        std::fs::write(main.join("new.txt"), "new").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "new work"]);
        assert!(std::process::Command::new("git").args(["init", "-q", "--bare"]).arg(&bare).status().unwrap().success());
        run(&["remote", "add", "origin", bare.to_str().unwrap()]);
        run(&["push", "-q", "origin", "main"]);
        run(&["checkout", "-q", "old"]);
        let s = Store::memory().unwrap();
        let p = add(&s, &main, None, false).unwrap();
        assert_eq!(p.branch.as_deref(), Some("old"), "the sync records the checkout");
        let main_tip = run(&["rev-parse", "main"]);

        let w = add_worktree(&s, p.id, "issue-9-x", None).unwrap();
        assert_eq!(run(&["-C", &w.path, "rev-parse", "HEAD"]), main_tip);
        assert!(Path::new(&w.path).join("new.txt").exists());
        assert!(w.base.as_deref().is_some_and(|b| b.starts_with("main @ ")), "{:?}", w.base);
        assert_eq!(run(&["rev-parse", "--abbrev-ref", "HEAD"]), "old");
    }

    #[test]
    fn a_new_worktree_starts_from_the_default_branch_not_the_checked_out_one() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        repo(&main);
        let s = Store::memory().unwrap();
        let p = add(&s, &main, None, false).unwrap();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C").arg(&main)
                .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
                .args(args).output().unwrap();
            assert!(out.status.success(), "{args:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        run(&["checkout", "-q", "--orphan", "old"]);
        std::fs::write(main.join("old.txt"), "old").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "old history"]);
        let main_tip = run(&["rev-parse", "main"]);
        let w = add_worktree(&s, p.id, "issue-1-x", None).unwrap();
        let tree_head = run(&["-C", &w.path, "rev-parse", "HEAD"]);
        assert_eq!(tree_head, main_tip);
        assert!(!Path::new(&w.path).join("old.txt").exists());
        assert!(w.base.as_deref().is_some_and(|b| b.starts_with("main @ ")), "{:?}", w.base);

        let from_old = add_worktree(&s, p.id, "issue-2-y", Some("old")).unwrap();
        assert!(Path::new(&from_old.path).join("old.txt").exists(), "an asked base is kept");
    }

    #[test]
    fn worktrees_made_and_removed_through_agentbench() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        repo(&main);
        let s = Store::memory().unwrap();
        let p = add(&s, &main, Some("mine"), false).unwrap();
        assert_eq!(p.name, "mine");

        let w = add_worktree(&s, p.id, "fix-login", None).unwrap();
        assert!(w.owned);
        assert_eq!(w.branch.as_deref(), Some("fix-login"));
        assert!(Path::new(&w.path).is_dir());
        assert!(add_worktree(&s, p.id, "bad..name", None).is_err());

        std::fs::write(Path::new(&w.path).join("wip.txt"), "x").unwrap();
        assert!(remove_worktree(&s, w.id, false).unwrap_err().0.contains("uncommitted"));
        remove_worktree(&s, w.id, true).unwrap();
        assert!(!Path::new(&w.path).exists());
        assert_eq!(s.worktrees(Some(p.id)).unwrap().len(), 1);
        let main_tree = s.main_worktree(p.id).unwrap();
        assert!(remove_worktree(&s, main_tree.id, true).is_err());
    }

    #[test]
    fn a_tree_an_agent_makes_later_is_picked_up_by_sync() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        repo(&main);
        let s = Store::memory().unwrap();
        let p = add(&s, &main, None, false).unwrap();
        git::add_worktree(&main, "agent-made", None).unwrap();
        assert!(sync_all(&s).unwrap());
        let names: Vec<_> = s.worktrees(Some(p.id)).unwrap().iter().map(|w| w.label()).collect();
        assert_eq!(names, ["main", "agent-made"]);
    }

    #[cfg(unix)]
    fn renamed_with_symlink(s: &Store, base: &Path) -> (Project, PathBuf, PathBuf, agentbench_core::SessionId) {
        let old = dunce::canonicalize(base).unwrap().join("pool");
        repo(&old);
        let p = add(s, &old, None, false).unwrap();
        let dead = s.main_worktree(p.id).unwrap();
        let session = s.add_session(dead.id, "pi", "t", None, None).unwrap();
        let new = old.with_file_name("pool-new");
        std::fs::rename(&old, &new).unwrap();
        (p, old, new, session.id)
    }

    #[cfg(unix)]
    #[test]
    fn a_session_whose_directory_was_renamed_and_symlinked_back_is_revived() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::memory().unwrap();
        let (p, old, new, session) = renamed_with_symlink(&s, dir.path());
        assert!(sync(&s, p.id, None).is_err(), "nothing there to read yet");
        s.db_for_test().execute("UPDATE worktrees SET missing = 1", []).unwrap();
        std::os::unix::fs::symlink(&new, &old).unwrap();
        let changed = sync(&s, p.id, None).unwrap();
        let trees = s.worktrees(Some(p.id)).unwrap();
        assert!(changed, "{trees:?}");
        assert_eq!(trees.len(), 1, "{trees:?}");
        assert!(!trees[0].missing && trees[0].main);
        assert_eq!(s.session(session).unwrap().worktree_id, trees[0].id);
        assert!(Path::new(&s.project(p.id).unwrap().path).exists());
        assert!(!sync(&s, p.id, None).unwrap(), "settled");
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_linked_worktree_that_comes_back_by_symlink_keeps_its_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(dir.path()).unwrap();
        let main = base.join("r");
        repo(&main);
        let s = Store::memory().unwrap();
        let p = add(&s, &main, None, false).unwrap();
        let side = git::add_worktree(&main, "feat", None).unwrap();
        sync(&s, p.id, None).unwrap();
        let wt = s.worktrees(Some(p.id)).unwrap().into_iter().find(|w| !w.main).unwrap();
        let session = s.add_session(wt.id, "pi", "t", None, None).unwrap();
        let moved = base.join("elsewhere");
        let out = std::process::Command::new(git::program())
            .arg("-C")
            .arg(&main)
            .args(["worktree", "move"])
            .arg(&side)
            .arg(&moved)
            .output()
            .unwrap();
        assert!(out.status.success());
        std::os::unix::fs::symlink(&moved, &side).unwrap();
        s.db_for_test().execute("UPDATE worktrees SET missing = 1 WHERE id = ?1", [wt.id]).unwrap();
        sync(&s, p.id, None).unwrap();
        let trees = s.worktrees(Some(p.id)).unwrap();
        assert!(trees.iter().all(|w| !w.missing), "{trees:?}");
        let live = trees.iter().find(|w| !w.main).unwrap();
        assert_eq!(s.session(session.id).unwrap().worktree_id, live.id);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_loop_at_the_old_path_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::memory().unwrap();
        let (p, old, _new, _) = renamed_with_symlink(&s, dir.path());
        std::os::unix::fs::symlink(&old, &old).unwrap();
        assert!(sync(&s, p.id, None).is_err());
        assert_eq!(s.worktrees(Some(p.id)).unwrap().len(), 1);
    }

    #[test]
    fn set_path_moves_the_project_and_its_main_tree_together() {
        let dir = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(dir.path()).unwrap();
        let old = base.join("a");
        repo(&old);
        let s = Store::memory().unwrap();
        let p = add(&s, &old, None, false).unwrap();
        let main = s.main_worktree(p.id).unwrap();
        let session = s.add_session(main.id, "pi", "t", None, None).unwrap();
        let new = base.join("b");
        std::fs::rename(&old, &new).unwrap();
        let moved = set_path(&s, p.id, new.to_str().unwrap(), &base).unwrap();
        assert_eq!(Path::new(&moved.path), new);
        let trees = s.worktrees(Some(p.id)).unwrap();
        assert_eq!(trees.len(), 1);
        assert_eq!(trees[0].id, main.id, "the record is the same one");
        assert!(!trees[0].missing);
        assert_eq!(s.session(session.id).unwrap().cwd, new.to_string_lossy());
    }

    #[test]
    fn set_path_refuses_hostile_and_unusable_paths() {
        let dir = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(dir.path()).unwrap();
        let home = base.join("home");
        let mine = home.join("mine");
        repo(&mine);
        let outside = base.join("outside");
        repo(&outside);
        let other = home.join("other");
        repo(&other);
        let s = Store::memory().unwrap();
        let p = add(&s, &mine, None, false).unwrap();
        let before = s.project(p.id).unwrap().path;
        let walk = format!("{}/../outside", mine.display());
        for bad in ["", "   ", walk.as_str(), outside.to_str().unwrap(), "/nope/not/here", other.join("missing").to_str().unwrap()] {
            assert!(set_path(&s, p.id, bad, &home).is_err(), "{bad:?}");
        }
        #[cfg(unix)]
        {
            let linked = home.join("sneaky");
            std::os::unix::fs::symlink(&outside, &linked).unwrap();
            assert!(set_path(&s, p.id, linked.to_str().unwrap(), &home).is_err(), "a link out of the home folder");
            let looped = home.join("loop");
            std::os::unix::fs::symlink(&looped, &looped).unwrap();
            assert!(set_path(&s, p.id, looped.to_str().unwrap(), &home).is_err());
        }
        add(&s, &other, None, false).unwrap();
        assert!(set_path(&s, p.id, other.to_str().unwrap(), &home).is_err(), "another project's folder");
        assert_eq!(s.project(p.id).unwrap().path, before);
        let plain = home.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert!(set_path(&s, p.id, plain.to_str().unwrap(), &home).is_err(), "not a repo");
    }
}
