//! The outcomes that END a run, exercised through the real binary (plan/0074).
//!
//! A process that exits cannot be observed from inside its own test: an aborted
//! materialize, the advisory environment check, the completeness gate's verdict
//! and the orchestrator's final hand-off all terminate the process, and their
//! exit code IS the contract each one publishes. So these run the built binary as
//! a subprocess and read the code and the output an operator would see.
//!
//! They live here rather than beside the code because cargo guarantees the
//! binary is built for an integration test; a unit test that spawned it could
//! silently exercise a stale build, which is exactly the trap this suite exists
//! to catch elsewhere.

use std::fs;
use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_host-lifecycle");
const RECEIPTS: &str = ".host-lifecycle-receipts";
const ENVHASH: &str = ".host-envhash";

fn run(args: &[&str]) -> (i32, String) {
    let out = Command::new(BIN).args(args).output().expect("host-lifecycle runs");
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.code().unwrap_or(-1), text)
}

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    assert!(ok, "git {args:?} failed in {}", dir.display());
}

fn fixture(name: &str) -> std::path::PathBuf {
    let base = std::env::temp_dir().join(format!("hl-exit-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).unwrap();
    base
}

/// A source repository with one commit, to materialize from.
fn seed_source(base: &Path) -> (std::path::PathBuf, String) {
    let src = base.join("src");
    fs::create_dir_all(&src).unwrap();
    git(&src, &["init", "-q", "-b", "main"]);
    git(&src, &["config", "user.email", "t@t"]);
    git(&src, &["config", "user.name", "t"]);
    fs::write(src.join("readme.txt"), "seed").unwrap();
    fs::write(src.join("hooks-script"), "#!/bin/sh\nexit 0\n").unwrap();
    git(&src, &["add", "-A"]);
    git(&src, &["commit", "-qm", "seed"]);
    let out = Command::new("git").arg("-C").arg(&src).args(["rev-parse", "HEAD"]).output().unwrap();
    let pin = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (src, pin)
}

// A materialize that cannot clone never reaches realized: it fails closed and
// leaves no receipt, because a receipt records an event that happened.
#[test]
fn materialize_run_aborts_on_failure() {
    let base = fixture("abort");
    fs::write(
        base.join(".host-software"),
        "[software \"ghost\"]\n\turl = /nonexistent/never/here.git\n\tpin = 0000000000000000000000000000000000000000\n",
    )
    .unwrap();
    let (code, _) = run(&["software", "--materialize", &base.to_string_lossy()]);
    assert_eq!(code, 2, "a clone that cannot run fails closed");
    assert!(!base.join(RECEIPTS).exists(), "an aborted run appends no provenance");
    let _ = fs::remove_dir_all(&base);
}

// The same, with a component that DID realize before the failing one: a receipt
// records a run that realized what it was asked to, so a run that aborted leaves
// none — not even for the components it got through first.
#[test]
fn materialize_abort_leaves_no_receipt_for_earlier_components() {
    let base = fixture("abort-partial");
    let (src, pin) = seed_source(&base);
    let host = base.join("host");
    fs::create_dir_all(&host).unwrap();
    fs::write(
        host.join(".host-software"),
        format!(
            "[software \"good\"]\n\turl = {}\n\tpin = {pin}\n\n[software \"ghost\"]\n\turl = /nonexistent/never/here.git\n\tpin = 0000000000000000000000000000000000000000\n",
            src.to_string_lossy()
        ),
    )
    .unwrap();
    let (code, text) = run(&["software", "--materialize", &host.to_string_lossy()]);
    assert_eq!(code, 2, "the run aborts: {text}");
    assert!(host.join("software").join("good").join("main").is_dir(), "the first component did realize");
    assert!(
        !host.join(RECEIPTS).exists(),
        "and no provenance survives the abort: {}",
        fs::read_to_string(host.join(RECEIPTS)).unwrap_or_default()
    );
    assert!(host.join(ENVHASH).is_file(), "the tree changed, so the fingerprint is refreshed");
    let _ = fs::remove_dir_all(&base);
}

// A materialize that realized worktrees records the event once and refreshes the
// fingerprint at the same call site.
#[test]
fn materialize_run_reaches_realized() {
    let base = fixture("realized");
    let (src, pin) = seed_source(&base);
    let host = base.join("host");
    fs::create_dir_all(&host).unwrap();
    fs::write(
        host.join(".host-software"),
        format!("[software \"demo\"]\n\turl = {}\n\tpin = {pin}\n", src.to_string_lossy()),
    )
    .unwrap();
    let (code, _) = run(&["software", "--materialize", &host.to_string_lossy()]);
    assert_eq!(code, 0);
    let receipts = fs::read_to_string(host.join(RECEIPTS)).expect("the event was recorded");
    assert_eq!(receipts.matches("[receipt \"materialize\" \"demo\"]").count(), 1);
    assert!(host.join(ENVHASH).is_file(), "the state was recorded beside it");
    let _ = fs::remove_dir_all(&base);
}

// Upstream tracking rides the worktree. Without it the first push from a fresh clone
// fails on configuration in a tree --verify-setup called complete, and an unattended
// run halts right there (call/0049 rule 13; host-lifecycle#26). Three claims: a created
// worktree tracks, an existing worktree heals on re-materialize, and a store that does
// not track the branch has no upstream invented for it.
#[test]
fn materialize_sets_upstream_on_the_worktree_it_creates() {
    let base = fixture("upstream");
    let (src, pin) = seed_source(&base);
    let host = base.join("host");
    fs::create_dir_all(&host).unwrap();
    fs::write(
        host.join(".host-software"),
        format!("[software \"demo\"]\n\turl = {}\n\tpin = {pin}\n", src.to_string_lossy()),
    )
    .unwrap();
    let cfg = |wt: &Path, key: &str| -> Option<String> {
        let out = Command::new("git").arg("-C").arg(wt).args(["config", "--get", key]).output().unwrap();
        if out.status.success() { Some(String::from_utf8_lossy(&out.stdout).trim().to_string()) } else { None }
    };

    let (code, text) = run(&["software", "--materialize", &host.to_string_lossy()]);
    assert_eq!(code, 0, "{text}");
    let wt = host.join("software").join("demo").join("main");
    assert_eq!(cfg(&wt, "branch.main.remote").as_deref(), Some("origin"), "the created worktree tracks");
    assert_eq!(cfg(&wt, "branch.main.merge").as_deref(), Some("refs/heads/main"));

    git(&wt, &["config", "--unset", "branch.main.remote"]);
    git(&wt, &["config", "--unset", "branch.main.merge"]);
    let (code, _) = run(&["software", "--materialize", &host.to_string_lossy()]);
    assert_eq!(code, 0);
    assert_eq!(cfg(&wt, "branch.main.remote").as_deref(), Some("origin"), "an existing worktree heals");

    git(&wt, &["config", "--unset", "branch.main.remote"]);
    git(&wt, &["config", "--unset", "branch.main.merge"]);
    git(&wt, &["update-ref", "-d", "refs/remotes/origin/main"]);
    let (code, _) = run(&["software", "--materialize", &host.to_string_lossy()]);
    assert_eq!(code, 0);
    assert_eq!(cfg(&wt, "branch.main.remote"), None, "no tracking is invented from nothing");

    let _ = fs::remove_dir_all(&base);
}

// The advisory reader's exit split: nothing recorded is the one non-zero outcome,
// and it routes to the op that records one. A recorded tree exits zero.
#[test]
fn env_check_cannot_proceed_without_record() {
    let base = fixture("envcheck");
    fs::write(base.join(".host-software"), "").unwrap();
    let dir = base.to_string_lossy().to_string();
    let (code, text) = run(&["env", "--check", &dir]);
    assert_eq!(code, 2, "no fingerprint recorded yet");
    assert!(text.contains("--materialize"), "the message routes to the op that records one: {text}");

    let (src, pin) = seed_source(&base);
    fs::write(
        base.join(".host-software"),
        format!("[software \"demo\"]\n\turl = {}\n\tpin = {pin}\n", src.to_string_lossy()),
    )
    .unwrap();
    assert_eq!(run(&["software", "--materialize", &dir]).0, 0);
    let (code, text) = run(&["env", "--check", &dir]);
    assert_eq!(code, 0, "a recorded tree never gates: {text}");
    let _ = fs::remove_dir_all(&base);
}

// The gate's verdict: a tree missing a required artifact hazards and exits one,
// naming the remedy, and it writes neither of the two data files.
#[test]
fn verify_setup_hazarded_verdict() {
    let base = fixture("gate");
    fs::write(
        base.join(".host-software"),
        "[software \"ghost\"]\n\turl = u\n\tpin = 0000000000000000000000000000000000000000\n",
    )
    .unwrap();
    let dir = base.to_string_lossy().to_string();
    let (code, text) = run(&["software", "--verify-setup", &dir]);
    assert_eq!(code, 1, "a missing required artifact gates the setup");
    assert!(text.contains("--materialize"), "the hazard names the remedy: {text}");
    assert!(!base.join(ENVHASH).exists(), "the gate writes no fingerprint");
    assert!(!base.join(RECEIPTS).exists(), "the gate writes no provenance");
    let _ = fs::remove_dir_all(&base);
}

// The orchestrator ends in the gate and returns its verdict; a second run over the
// tree it made performs no step whose precondition now holds.
#[test]
fn bootstrap_completion_starts_the_gate() {
    let base = fixture("bootstrap");
    let (src, pin) = seed_source(&base);
    let host = base.join("host");
    fs::create_dir_all(&host).unwrap();
    git(&host, &["init", "-q", "-b", "main"]);
    fs::write(
        host.join(".host-software"),
        format!("[software \"demo\"]\n\turl = {}\n\tpin = {pin}\n\thooks = hooks-script\n\tartifact = hooks-script 306c6ca7407560340797866e077e053627ad409277d1b9da58106fce4cf717cb\n", src.to_string_lossy()),
    )
    .unwrap();
    let dir = host.to_string_lossy().to_string();
    let (code, text) = run(&["bootstrap", &dir]);
    assert_eq!(code, 0, "the tree it made passes the gate it ends with: {text}");
    assert!(text.contains("verify the setup is complete"), "the gate is the last step: {text}");
    assert!(host.join("software").join("demo").join("main").is_dir(), "it materialized the tree");

    let (code2, text2) = run(&["bootstrap", &dir]);
    assert_eq!(code2, 0);
    assert!(text2.contains("skip     materialize"), "the second run skips what is done: {text2}");
    let _ = fs::remove_dir_all(&base);
}

// A step that FAILS ends the run: the orchestrator reports it and never reaches
// the gate, so nothing speaks for a setup it did not finish. (Distinct from a step
// it merely cannot perform, below.)
#[test]
fn bootstrap_abandons_on_a_failed_step() {
    let base = fixture("bootabandon");
    let (src, pin) = seed_source(&base);
    // The component offers a skill, so the link step has work to do.
    fs::create_dir_all(src.join("skills").join("tend")).unwrap();
    fs::write(src.join("skills").join("tend").join("SKILL.md"), "# tend\n").unwrap();
    git(&src, &["add", "-A"]);
    git(&src, &["commit", "-qm", "skill"]);
    let out = Command::new("git").arg("-C").arg(&src).args(["rev-parse", "HEAD"]).output().unwrap();
    let pin2 = String::from_utf8_lossy(&out.stdout).trim().to_string();
    assert_ne!(pin, pin2);

    let host = base.join("host");
    fs::create_dir_all(&host).unwrap();
    // `.claude` is a FILE, so the link step cannot create its directory.
    fs::write(host.join(".claude"), "not a directory\n").unwrap();
    fs::write(
        host.join(".host-software"),
        format!("[software \"demo\"]\n\turl = {}\n\tpin = {pin2}\n", src.to_string_lossy()),
    )
    .unwrap();
    let (code, text) = run(&["bootstrap", &host.to_string_lossy()]);
    assert_eq!(code, 1, "the failed step ends the run: {text}");
    assert!(text.contains("skill"), "and says which step failed: {text}");
    assert!(!text.contains("setup complete"), "the gate never speaks for an unfinished run: {text}");
    assert!(!text.contains("install the commit hooks"), "later steps did not run: {text}");
    let _ = fs::remove_dir_all(&base);
}

// A step the orchestrator cannot perform does not end the run: the artifact it
// cannot build is reported as owed, the run reaches the gate anyway, and the gate
// states the verdict. Bootstrap never builds the recorded recipe itself — that
// recipe is written for the pinned toolchain container, not for whatever rust is
// on this machine.
#[test]
fn bootstrap_reaches_the_gate_after_an_unperformable_step() {
    let base = fixture("bootfail");
    let (src, pin) = seed_source(&base);
    // The component provides the commit gate but its recorded build cannot run, so
    // the step the hook install depends on fails.
    fs::write(src.join("hooks-script"), "#!/bin/bash\nexit 0\n").unwrap();
    git(&src, &["add", "-A"]);
    git(&src, &["commit", "-qm", "hooks"]);
    let out = Command::new("git").arg("-C").arg(&src).args(["rev-parse", "HEAD"]).output().unwrap();
    let pin2 = String::from_utf8_lossy(&out.stdout).trim().to_string();
    assert_ne!(pin, pin2);
    let host = base.join("host");
    fs::create_dir_all(&host).unwrap();
    fs::write(
        host.join(".host-software"),
        format!(
            "[software \"gate\"]\n\turl = {}\n\tpin = {pin2}\n\thooks = hooks-script\n\tbuild = touch ambient-build-ran\n\tartifact = bin/gate 0000\n",
            src.to_string_lossy()
        ),
    )
    .unwrap();
    let dir = host.to_string_lossy().to_string();
    let (code, text) = run(&["bootstrap", &dir]);
    assert_eq!(code, 1, "the gate's verdict is the run's: {text}");
    assert!(text.contains("owed     gate artifact is absent"), "the owed artifact is named: {text}");
    assert!(text.contains("--verify-build"), "and the toolchain-correct way to produce it: {text}");
    assert!(
        !host.join("software").join("gate").join("main").join("ambient-build-ran").exists(),
        "the recorded build is never shelled into the ambient toolchain"
    );
    assert!(text.contains("HAZARD"), "the gate reports the gap it left: {text}");
    assert!(!text.contains("setup complete"), "and never reports a setup it did not finish");
    let _ = fs::remove_dir_all(&base);
}

/// A host fixture with the two rooms and a git repository, so the sweep's walk
/// (`git ls-files`) sees its documents.
fn host_fixture(name: &str) -> std::path::PathBuf {
    let base = fixture(name);
    git(&base, &["init", "-q", "-b", "main"]);
    git(&base, &["config", "user.email", "t@t"]);
    git(&base, &["config", "user.name", "t"]);
    fs::create_dir_all(base.join("plan").join("0074-materialize")).unwrap();
    fs::write(base.join("plan").join("0074-materialize").join("README.md"), "# m\n").unwrap();
    fs::create_dir_all(base.join("call")).unwrap();
    fs::write(base.join("call").join("0045-store-model.md"), "# d\n").unwrap();
    base
}

fn commit_all(dir: &Path) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", "docs"]);
}

// The sweep's exit split, end to end: a tree whose references all resolve and
// render is clean; bare issue numbers advise; a dead register pointer gates.
#[test]
fn refs_check_splits_clean_advisory_and_dead() {
    let base = host_fixture("refs-split");
    let dir = base.to_string_lossy().to_string();

    fs::write(base.join("README.md"), "governed by [plan/0074](plan/0074-materialize/README.md)\n").unwrap();
    commit_all(&base);
    let (code, text) = run(&["refs", "--check", &dir]);
    assert_eq!(code, 0, "every reference resolves and renders: {text}");

    fs::write(base.join("README.md"), "see #17 for the reason\n").unwrap();
    commit_all(&base);
    let (code, text) = run(&["refs", "--check", &dir]);
    assert_eq!(code, 3, "a bare issue number advises: {text}");
    assert!(text.contains("Advisory"), "and says so: {text}");
    assert!(
        text.contains("only you know which tracker each meant"),
        "with every reference bare, no command is manufactured for one: {text}"
    );

    fs::write(base.join("README.md"), "see plan/0099 and #17\n").unwrap();
    commit_all(&base);
    let (code, text) = run(&["refs", "--check", &dir]);
    assert_eq!(code, 1, "a dead pointer gates: {text}");
    assert!(text.contains("DEAD") && text.contains("plan/0099"), "naming it: {text}");
    let _ = fs::remove_dir_all(&base);
}

// The record layer is never reported. An append-only log is not rewritten to
// satisfy a checker, so the exclusion list the prose gate honours is the same one
// the sweep reads.
#[test]
fn refs_check_never_reports_the_record_layer() {
    let base = host_fixture("refs-record");
    let dir = base.to_string_lossy().to_string();
    fs::write(base.join("MEMORY.md"), "the append-only log cites #17 and #18 and plan/0099\n").unwrap();
    fs::write(base.join(".host-lintignore"), "MEMORY.md\n").unwrap();
    commit_all(&base);
    let (code, text) = run(&["refs", "--check", &dir]);
    assert_eq!(code, 0, "an excluded record is not swept, dead pointer or not: {text}");
    assert!(!text.contains("MEMORY.md"), "and is not named: {text}");
    let _ = fs::remove_dir_all(&base);
}

// Resolving one reference, through the real binary: the emission the caller asked
// for, and a usage exit for text that is not a reference.
#[test]
fn resolve_emits_the_form_asked_for() {
    let base = host_fixture("refs-resolve");
    let dir = base.to_string_lossy().to_string();
    let (code, text) = run(&["resolve", "plan/0074#write-spec", &dir]);
    assert_eq!(code, 0);
    assert!(text.trim().ends_with("README.md#write-spec"), "the anchor survives: {text}");
    let (code, text) = run(&["resolve", "call/0045", "--markdown", &dir]);
    assert_eq!(code, 0);
    assert!(text.contains("[call/0045](call/0045-store-model.md)"), "{text}");
    let (code, _) = run(&["resolve", "plan/74", &dir]);
    assert_eq!(code, 2, "text that is not a reference is a usage error");
    let (code, text) = run(&["resolve", "plan/0099", &dir]);
    assert_eq!(code, 1, "a reference this room cannot resolve fails: {text}");
    assert!(text.contains("unresolved here"), "{text}");
    let _ = fs::remove_dir_all(&base);
}

// The forge emissions, which no test reached until the review mutated them and
// watched every test stay green: a reference that names its repository resolves
// to that repository's tracker, and a bare number is refused rather than pointed
// at whichever remote happens to be local.
#[test]
fn resolve_builds_forge_urls_from_the_named_repository() {
    let base = host_fixture("refs-forge");
    git(&base, &["remote", "add", "origin", "https://github.com/anowner/arepo.git"]);
    fs::write(base.join("README.md"), "x\n").unwrap();
    commit_all(&base);
    let dir = base.to_string_lossy().to_string();

    let (code, text) = run(&["resolve", "anowner/other#17", "--url", &dir]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(text.trim(), "https://github.com/anowner/other/issues/17");

    let (code, text) = run(&["resolve", "other#17", "--markdown", &dir]);
    assert_eq!(code, 0, "a bare component name takes the origin's owner: {text}");
    assert_eq!(text.trim(), "[anowner/other#17](https://github.com/anowner/other/issues/17)");

    let (code, text) = run(&["resolve", "#17", "--url", &dir]);
    assert_eq!(code, 1, "a bare number names no repository: {text}");
    assert!(text.contains("names no repository"), "{text}");

    // A register URL uses the repository's own default branch, not a literal.
    let (code, text) = run(&["resolve", "plan/0074", "--url", &dir]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("/blob/main/plan/0074-materialize/README.md"), "{text}");
    let _ = fs::remove_dir_all(&base);
}

// A checker that cannot read anything must not report a clean tree, and the
// record layer is excluded whether or not the project has authored its list.
#[test]
fn refs_check_fails_closed_on_an_empty_corpus() {
    let base = fixture("refs-empty");
    let (code, text) = run(&["refs", "--check", &base.to_string_lossy()]);
    assert_eq!(code, 2, "nothing to sweep is not a pass: {text}");
    assert!(text.contains("no authored markdown"), "{text}");

    let host = host_fixture("refs-noignore");
    // No .host-lintignore at all, as a freshly scaffolded project has.
    fs::write(host.join("MEMORY.md"), "the log cites plan/0099 and #17\n").unwrap();
    fs::write(host.join("README.md"), "clean\n").unwrap();
    commit_all(&host);
    let (code, text) = run(&["refs", "--check", &host.to_string_lossy()]);
    assert_eq!(code, 0, "the append-only log is excluded by construction: {text}");
    assert!(!text.contains("MEMORY.md"), "{text}");
    let _ = fs::remove_dir_all(&base);
    let _ = fs::remove_dir_all(&host);
}

// The refusal a weak agent's invented flag deserves: the reason, and the action
// that does work.
#[test]
fn refs_fix_refuses_with_the_reason() {
    let base = host_fixture("refs-fix");
    fs::write(base.join("README.md"), "see #17\n").unwrap();
    commit_all(&base);
    let (code, text) = run(&["refs", "--fix", &base.to_string_lossy()]);
    assert_eq!(code, 2);
    assert!(text.contains("no --fix"), "{text}");
    assert!(text.contains("#17"), "naming a real reference from this tree, never a placeholder: {text}");
    assert!(!text.contains("resolve owner/repo"), "and no command carries the placeholder: {text}");
    let _ = fs::remove_dir_all(&base);
}

// The migration through the real binary: it rewrites the recipe, says what it
// changed, and a second run reports nothing to do.
#[test]
fn migrate_recipe_is_tool_carried_and_idempotent() {
    let base = fixture("migrate-recipe");
    fs::write(
        base.join(".host-software"),
        "[software \"c\"]\n\turl = u\n\tpin = p\n\trepro-exempt = call/0031\n\thermetic-exempt = call/0032\n",
    )
    .unwrap();
    let dir = base.to_string_lossy().to_string();

    let (code, text) = run(&["migrate-recipe", &dir]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("`repro-exempt` -> `repro-waiver`"), "it names the rename: {text}");
    assert!(text.contains("never read by any release"), "and why the other line goes: {text}");
    let after = fs::read_to_string(base.join(".host-software")).unwrap();
    assert!(after.contains("repro-waiver = call/0031") && !after.contains("hermetic-exempt"), "{after}");

    let (code, text) = run(&["migrate-recipe", &dir]);
    assert_eq!(code, 0);
    assert!(text.contains("no retired key"), "a second run has nothing to do: {text}");
    assert_eq!(fs::read_to_string(base.join(".host-software")).unwrap(), after, "and changes nothing");

    // A tree with no recipe at all says so rather than reporting success.
    let empty = fixture("migrate-recipe-none");
    let (code, text) = run(&["migrate-recipe", &empty.to_string_lossy()]);
    assert_eq!(code, 2, "no recipe is not a clean migration: {text}");
    let _ = fs::remove_dir_all(&base);
    let _ = fs::remove_dir_all(&empty);
}

/// A markdown tree with one milestone, for the sweep to read.
fn refs_fixture(name: &str) -> std::path::PathBuf {
    let base = fixture(name);
    git(&base, &["init", "-q", "-b", "main"]);
    git(&base, &["config", "user.email", "t@t"]);
    git(&base, &["config", "user.name", "t"]);
    fs::create_dir_all(base.join("plan").join("0074-materialize")).unwrap();
    fs::write(base.join("plan").join("0074-materialize").join("README.md"), "# m\n").unwrap();
    base
}

// A document the walk listed and could not open is a hole in the corpus, never a
// silent skip. Both causes reproduce the same way: git C-quotes a path holding a
// non-ASCII byte, and a permission or encoding failure closes the file. Counting
// either as swept let a dead pointer inside it ship as a clean verdict.
#[test]
fn an_unreadable_document_gates_rather_than_being_counted_as_swept() {
    let base = refs_fixture("refs-unread");
    let dir = base.to_string_lossy().to_string();
    fs::write(base.join("README.md"), "ok [plan/0074](plan/0074-materialize/README.md)\n").unwrap();

    // A path git will C-quote, holding a dead pointer. It must be read.
    fs::write(base.join("naïve.md"), "a dead one: plan/0099\n").unwrap();
    let (code, text) = run(&["refs", "--check", &dir]);
    assert_eq!(code, 1, "the quoted path is read, and gates: {text}");
    assert!(text.contains("naïve.md"), "and is named: {text}");
    fs::remove_file(base.join("naïve.md")).unwrap();

    // A document that cannot be opened at all is reported and gates.
    let locked = base.join("locked.md");
    fs::write(&locked, "a dead one: plan/0098\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let (code, text) = run(&["refs", "--check", &dir]);
        assert_eq!(code, 1, "an unread document gates: {text}");
        assert!(text.contains("UNREAD") && text.contains("locked.md"), "{text}");
        assert!(
            text.contains("2 authored doc(s) read of 3 listed"),
            "the count is honest and names the corpus it read: {text}"
        );
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
    }
    let _ = fs::remove_dir_all(&base);
}

// The exclusion list is the concrete form of the append-only rule, so the
// spellings an operator naturally writes have to work: three of five were silent
// no-ops, and a declared record was then swept and told to rewrite itself.
#[test]
fn every_exclusion_spelling_excludes_the_record_it_names() {
    let base = refs_fixture("refs-ignore");
    let dir = base.to_string_lossy().to_string();
    fs::create_dir_all(base.join("archive")).unwrap();
    fs::write(base.join("README.md"), "ok\n").unwrap();
    fs::write(base.join("archive").join("journal.md"), "the log records plan/0099\n").unwrap();

    for spelling in ["/archive/journal.md", "archive", "./archive/journal.md", "archive/**", "archive/"] {
        fs::write(base.join(".host-lintignore"), format!("{spelling}\n")).unwrap();
        let (code, text) = run(&["refs", "--check", &dir]);
        assert_eq!(code, 0, "`{spelling}` must exclude the record, not gate on it: {text}");
        assert!(text.contains("1 document(s) were excluded"), "and say it withheld one: {text}");
    }

    // A re-inclusion silently withdrew a live document from coverage instead of
    // restoring it, so the list says plainly what it cannot do.
    fs::write(base.join(".host-lintignore"), "*.md\n!README.md\n").unwrap();
    let (code, text) = run(&["refs", "--check", &dir]);
    assert_eq!(code, 2, "an unsupported pattern fails closed: {text}");
    assert!(text.contains("re-inclusion is not supported"), "{text}");
    let _ = fs::remove_dir_all(&base);
}

// The list is read from the repository root while the listing is relative to the
// directory swept, so an invocation below the root lost every exclusion and told
// the operator to rewrite files their own list calls the immutable record.
#[test]
fn a_subdirectory_sweep_still_honours_the_root_exclusion_list() {
    let base = refs_fixture("refs-subdir");
    fs::create_dir_all(base.join("notes")).unwrap();
    fs::write(base.join("README.md"), "ok\n").unwrap();
    fs::write(base.join(".host-lintignore"), "notes/journal.md\n").unwrap();
    fs::write(base.join("notes").join("journal.md"), "the log records plan/0099\n").unwrap();
    fs::write(base.join("notes").join("live.md"), "governed by plan/0074\n").unwrap();

    let (code, text) = run(&["refs", "--check", &base.join("notes").to_string_lossy()]);
    assert_eq!(code, 0, "the declared record is excluded from below the root too: {text}");
    assert!(!text.contains("journal.md"), "and is never named: {text}");
    let _ = fs::remove_dir_all(&base);
}

// Whatever the sweep did not check, the verdict says so — on every verdict it can
// reach. Printing the disclosure on the clean branch alone meant it never printed
// in a software repository, which is the one case it exists for.
#[test]
fn the_verdict_discloses_what_it_did_not_check_on_every_exit() {
    let base = fixture("refs-disclose");
    git(&base, &["init", "-q", "-b", "main"]);
    git(&base, &["config", "user.email", "t@t"]);
    git(&base, &["config", "user.name", "t"]);
    let dir = base.to_string_lossy().to_string();
    fs::write(base.join(".host-lintignore"), "MEMORY-ARCHIVE.md\n").unwrap();
    fs::write(base.join("MEMORY-ARCHIVE.md"), "a record\n").unwrap();
    // A repository holding no room, citing its governing host's registers, plus
    // one bare issue number to push the verdict onto the advisory branch.
    fs::write(base.join("README.md"), "governed by plan/0074 and call/0045; see #17\n").unwrap();

    let (code, text) = run(&["refs", "--check", &dir]);
    assert_eq!(code, 3, "{text}");
    assert!(text.contains("1 document(s) were excluded"), "the withheld record is disclosed: {text}");
    assert!(text.contains("2 register reference(s)"), "and the unchecked registers too: {text}");
    assert!(text.contains("no plan/ or call/ room here"), "and that no room was found: {text}");
    let _ = fs::remove_dir_all(&base);
}

// The remedy names THIS repository. A hardcoded slug handed every adopter a
// command that rewrote their own reference into a link to another project's
// tracker, and the weak-agent acceptance is the evidence the command gets run.
#[test]
fn the_remedy_never_guesses_whose_tracker_a_bare_number_names() {
    // This replaces a test that asserted the opposite. Deriving the remedy from the
    // origin remote looked right and is wrong in the case that matters: in a host
    // repository the origin is the host while most bare numbers name a component's
    // issues, so the printed command rewrote the reference to the wrong tracker, and
    // the weak-agent acceptance is the evidence that it gets run verbatim.
    let base = refs_fixture("refs-remedy");
    let dir = base.to_string_lossy().to_string();
    git(&base, &["remote", "add", "origin", "https://github.com/acme/widget.git"]);
    fs::write(base.join("README.md"), "closing #7 today\n").unwrap();

    for args in [vec!["refs", "--check", &dir], vec!["refs", "--fix", &dir]] {
        let (_, text) = run(&args);
        assert!(
            !text.contains("acme/widget#7"),
            "a bare #7 is never qualified with the origin remote: {text}"
        );
        assert!(
            !text.contains("resolve owner/repo"),
            "and no runnable command carries the placeholder: {text}"
        );
    }

    // The refusal still locates the debt, naming the bare reference it found rather
    // than a shape: the operator has to know where to start even though the tool
    // cannot say whose tracker it belongs to.
    let (_, refusal) = run(&["refs", "--fix", &dir]);
    assert!(refusal.contains("#7"), "the refusal names the real bare reference: {refusal}");

    // With a qualified reference present, the worked example is that one, because it
    // exists in the tree and resolves as written.
    fs::write(base.join("README.md"), "closing #7 today, unlike acme/other#12\n").unwrap();
    let (_, text) = run(&["refs", "--check", &dir]);
    assert!(
        text.contains("acme/other#12"),
        "the example is a reference the tree already carries qualified: {text}"
    );
    assert!(
        !text.contains("acme/widget#7"),
        "and never the guessed qualification of the bare one: {text}"
    );
    let _ = fs::remove_dir_all(&base);
}

// An unrecognised flag became the directory, so `resolve plan/0077 --md .` was
// reported as a reference that does not resolve, and `migrate-recipe --dry-run`
// rewrote the recipe it was asked to preview.
#[test]
fn an_unknown_flag_is_a_usage_error_rather_than_a_verdict() {
    let base = refs_fixture("refs-flags");
    let dir = base.to_string_lossy().to_string();
    fs::write(base.join("README.md"), "ok\n").unwrap();

    let (code, text) = run(&["resolve", "plan/0074", "--md", &dir]);
    assert_eq!(code, 2, "a mistyped flag is a usage error: {text}");
    assert!(text.contains("unknown flag"), "{text}");
    let (code, _) = run(&["resolve", "plan/0074", &dir]);
    assert_eq!(code, 0, "and the reference itself resolves fine");

    let (code, text) = run(&["resolve", "plan/0074", "/no/such/directory"]);
    assert_eq!(code, 2, "an unread root is a usage error, not an unresolved reference: {text}");
    assert!(text.contains("not a directory"), "{text}");

    fs::write(base.join(".host-software"), "[software \"c\"]\n\trepro-exempt = call/0031\n").unwrap();
    let (code, text) = run(&["migrate-recipe", "--dry-run", &dir]);
    assert_eq!(code, 2, "a flag the verb does not have never writes: {text}");
    let after = fs::read_to_string(base.join(".host-software")).unwrap();
    assert!(after.contains("repro-exempt"), "and the recipe is untouched: {after}");
    let _ = fs::remove_dir_all(&base);
}

// The migration rewrites the reproducibility anchor, so what it does NOT change
// matters as much as what it does: a Windows recipe kept its line terminators, a
// symlinked recipe is written through rather than replaced.
#[test]
fn the_migration_preserves_everything_it_did_not_rename() {
    let base = fixture("migrate-shape");
    let dir = base.to_string_lossy().to_string();
    fs::write(base.join(".host-software"), "[software \"c\"]\r\n\turl = u\r\n\trepro-exempt = call/0031\r\n").unwrap();
    let (code, text) = run(&["migrate-recipe", &dir]);
    assert_eq!(code, 0, "{text}");
    let after = fs::read_to_string(base.join(".host-software")).unwrap();
    assert_eq!(
        after, "[software \"c\"]\r\n\turl = u\r\n\trepro-waiver = call/0031\r\n",
        "every line terminator survives the rename"
    );

    #[cfg(unix)]
    {
        let linked = fixture("migrate-symlink");
        fs::create_dir_all(linked.join("real")).unwrap();
        fs::write(linked.join("real").join("recipe"), "[software \"c\"]\n\trepro-exempt = call/0031\n").unwrap();
        std::os::unix::fs::symlink("real/recipe", linked.join(".host-software")).unwrap();
        let (code, text) = run(&["migrate-recipe", &linked.to_string_lossy()]);
        assert_eq!(code, 0, "{text}");
        assert!(
            fs::symlink_metadata(linked.join(".host-software")).unwrap().file_type().is_symlink(),
            "the link survives"
        );
        assert!(
            fs::read_to_string(linked.join("real").join("recipe")).unwrap().contains("repro-waiver"),
            "and the real recipe is the one that migrated"
        );
        let _ = fs::remove_dir_all(&linked);
    }
    let _ = fs::remove_dir_all(&base);
}

// The sibling walk fails closed too (agentic-host plan/0078). `tracked_markdown` feeds
// reconcile and the task gate, and it used to drop a document it could not read with a
// bare `if let Ok(content)`, so those checkers reported over a corpus with a hole in it.
// plan/0077 closed this for the reference sweep; the walk its siblings share kept it.
#[cfg(unix)]
#[test]
fn the_shared_walk_refuses_a_document_it_cannot_read() {
    use std::os::unix::fs::PermissionsExt;
    let base = refs_fixture("shared-walk-unread");
    fs::write(base.join("PLAN.md"), "# PLAN\n\nThe register.\n").unwrap();
    fs::write(base.join("locked.md"), "# Locked\n\nProse.\n").unwrap();
    git(&base, &["add", "-A"]);
    git(&base, &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "init"]);
    fs::set_permissions(base.join("locked.md"), fs::Permissions::from_mode(0o000)).unwrap();

    let (code, out) = run(&["reconcile", base.to_str().unwrap()]);
    let _ = fs::set_permissions(base.join("locked.md"), fs::Permissions::from_mode(0o644));

    assert_ne!(code, 0, "a checker cannot report over a corpus it did not fully read: {out}");
    assert!(
        out.contains("locked.md"),
        "the refusal names the document it could not read, so the operator can fix it: {out}"
    );
}

// A ledger `verify` has to be falsifiable in the adopter's own tree. This answers about
// the running binary and reads no tree, so an entry can require a capability without
// also requiring a clean project (call/0048).
#[test]
fn a_capability_answers_for_the_binary_and_not_the_tree() {
    // Absent is the state that must be reachable: a binary too old to know the name
    // fails the condition rather than passing it. That is the whole point — an
    // adopter's older binary is the fixture the ledger entry's verify has to fail on.
    let (code, text) = run(&["capability", "a-capability-no-build-will-carry"]);
    assert_eq!(code, 1, "an unknown capability is absent, never assumed: {text}");

    let (code, text) = run(&["capability"]);
    assert_eq!(code, 2, "a missing name is a usage error: {text}");
    assert!(text.contains("refs-check"), "and the usage lists what this binary carries: {text}");

    // Every name the usage lists answers carried. Read from the binary's own usage rather
    // than from a copy here, so the listing and the lookup cannot disagree; a hardcoded
    // list stops covering the next name added, which is the drift this guards.
    let names: Vec<String> = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("names:"))
        .expect("usage lists the declared names")
        .split(',')
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .collect();
    assert!(names.len() >= 6, "the registry is non-trivial: {names:?}");
    for name in &names {
        let (code, _) = run(&["capability", name]);
        assert_eq!(code, 0, "declared capability {name} is carried");
    }

    // The claim with teeth: every VERB a capability is declared against actually dispatches,
    // so the registry cannot promise a mode that was removed or renamed. This list is
    // hardcoded because the usage prints names and not verbs; extend it when a capability
    // is declared against a verb not already here.
    for verb in ["refs", "migrate-recipe", "migrate-receipts", "prose", "software"] {
        let (_, text) = run(&[verb]);
        assert!(
            !text.contains("usage: host-lifecycle <validate"),
            "{verb} dispatches rather than falling through to the top-level usage: {text}"
        );
    }

    // It reads no tree: the answer is the same from a directory that is not a project.
    let (code, _) = run(&["capability", "refs-check"]);
    assert_eq!(code, 0, "the answer does not depend on where it was run");
}

// The declared floor is enforced where a claim is written. It was parsed, stored and
// only ever printed, so an adopter on an older binary could record an entry describing
// behaviour their tool does not have, and the record then said the work was done.
#[test]
fn a_floor_above_this_binary_refuses_the_record() {
    let base = host_fixture("floor");
    let template = base.join("host-template");
    fs::create_dir_all(&template).unwrap();
    // A floor no build of this tool will ever meet, so the test cannot rot into a pass
    // the way a near-future version would.
    fs::write(
        template.join("UPGRADING.md"),
        "# Upgrading\n\n[upgrade \"BASE-entry\"]\n    title    = The baseline\n    action   = Nothing to do.\n\n[upgrade \"FUTURE-floor\"]\n    title    = From a tool that does not exist yet\n    action   = Nothing to do.\n    requires = host-lifecycle v99.0.0\n    verify   = host-lifecycle capability refs-check\n",
    )
    .unwrap();
    fs::write(base.join(".host"), "template = \"t\"\nbaseline = \"BASE-entry\"\nname = \"acme\"\n").unwrap();
    commit_all(&base);

    let (code, text) = run(&["upgrade", "--record", "FUTURE-floor", &base.to_string_lossy()]);
    assert_ne!(code, 0, "a claim above the floor is refused: {text}");
    assert!(text.contains("v99.0.0"), "and the refusal names the floor: {text}");
    let _ = fs::remove_dir_all(&base);
}

// The gate judges the record; the sweep judges the working tree (call/0048). An
// uncommitted draft carrying a dead pointer must not stop a release over a file the
// release does not ship, and must still be caught by the walk that reads drafts.
#[test]
fn the_gate_judges_the_record_and_the_sweep_the_working_tree() {
    let base = refs_fixture("gate-corpus");
    let dir = base.to_string_lossy().to_string();
    fs::write(base.join("PLAN.md"), "# P\n\n[plan/0074](plan/0074-materialize/README.md)\n").unwrap();
    commit_all(&base);
    // A draft that exists but is not recorded.
    fs::write(base.join("draft.md"), "# D\n\nSee plan/0099.\n").unwrap();

    let (gate, gate_text) = run(&["refs", "--gate", &dir]);
    assert_eq!(gate, 0, "the gate does not judge an uncommitted draft: {gate_text}");
    assert!(!gate_text.contains("draft.md"), "and does not name it: {gate_text}");

    let (sweep, sweep_text) = run(&["refs", "--check", &dir]);
    assert_eq!(sweep, 1, "the sweep reads drafts and finds the dead pointer: {sweep_text}");
    assert!(sweep_text.contains("draft.md"), "naming it: {sweep_text}");

    // Once recorded, the gate judges it, so the corpus is the difference rather than
    // the detection.
    commit_all(&base);
    let (gate, gate_text) = run(&["refs", "--gate", &dir]);
    assert_eq!(gate, 1, "a recorded dead pointer gates: {gate_text}");
    assert!(gate_text.contains("DEAD"), "naming the cause: {gate_text}");
    let _ = fs::remove_dir_all(&base);
}

// The gate's exit partition has two outcomes, not three. Legibility debt is disclosed
// as a count and never enumerated: shown that census inside a green gate, the real
// weak model abandoned its task to remediate references in both repeats.
#[test]
fn the_gate_never_returns_the_advisory_code() {
    let base = refs_fixture("gate-advisory");
    let dir = base.to_string_lossy().to_string();
    fs::write(base.join("PLAN.md"), "# P\n\nsee #17 and #18 for the reasons\n").unwrap();
    commit_all(&base);

    let (gate, gate_text) = run(&["refs", "--gate", &dir]);
    assert_eq!(gate, 0, "legibility debt never gates: {gate_text}");
    assert!(gate_text.contains("legibility debt"), "it is disclosed as a count: {gate_text}");
    assert!(!gate_text.contains("bare     "), "and never enumerated per file: {gate_text}");
    assert!(gate_text.contains("refs --check"), "the census is asked for by name: {gate_text}");

    let (sweep, _) = run(&["refs", "--check", &dir]);
    assert_eq!(sweep, 3, "the same tree advises under the sweep, so the split is the policy");
    let _ = fs::remove_dir_all(&base);
}

// An unread document gates whichever walk listed it: the corpus decides what is
// listed, never whether a hole in it may be reported as clean.
#[cfg(unix)]
#[test]
fn an_unread_document_gates_either_walk() {
    use std::os::unix::fs::PermissionsExt;
    let base = refs_fixture("gate-unread");
    let dir = base.to_string_lossy().to_string();
    fs::write(base.join("PLAN.md"), "# P\n\nplain\n").unwrap();
    fs::write(base.join("locked.md"), "# L\n\nplain\n").unwrap();
    commit_all(&base);
    fs::set_permissions(base.join("locked.md"), fs::Permissions::from_mode(0o000)).unwrap();

    let (gate, gate_text) = run(&["refs", "--gate", &dir]);
    let (sweep, sweep_text) = run(&["refs", "--check", &dir]);
    let _ = fs::set_permissions(base.join("locked.md"), fs::Permissions::from_mode(0o644));

    assert_eq!(gate, 1, "the gate refuses a corpus with a hole in it: {gate_text}");
    assert_eq!(sweep, 1, "and so does the sweep: {sweep_text}");
    assert!(gate_text.contains("UNREAD"), "naming the cause: {gate_text}");
    let _ = fs::remove_dir_all(&base);
}

// The composition, which is the whole change and which nothing has ever executed: a
// manifest `recheck =` string, run by `software --check`, re-opening a `done` receipt
// when the gate finds a dead pointer. `#gate-mode` tests the mode's exits and
// `#template-wiring` will test the manifest's text; neither proves they meet.
#[test]
fn a_dead_pointer_reopens_the_verify_receipt_through_the_manifest() {
    let outer = fixture("composition-outer");
    let (src, pin) = seed_source(&outer);
    let base = refs_fixture("composition");
    let dir = base.to_string_lossy().to_string();
    let template = base.join("host-template");
    fs::create_dir_all(&template).unwrap();
    fs::write(template.join("UPGRADING.md"), "# Upgrading\n").unwrap();
    // The wiring landing three will ship, exercised here against the real binary.
    fs::write(
        template.join("lifecycle.manifest"),
        // The condition names `host-lifecycle` bare, exactly as the shipped manifest
        // does. The binary under test is not on PATH, so this passes only because the
        // recheck rewrites the invocation to the running executable rather than
        // resolving it from PATH (host-lifecycle#24).
        "[phase \"verify\"]\n\torder     = 5\n\tmodality  = unconditional\n\tcommand   = host-lifecycle software --check\n\tskill     = verify\n\tevidence  = gate sweep green\n\tskippable = false\n\trecheck   = host-lifecycle refs --gate .\n",
    )
    .unwrap();
    fs::write(base.join(".host"), "template = \"t\"\nbaseline = \"b\"\nname = \"acme\"\n").unwrap();
    // A real component, materialized, so the recipe half of the gate is green and the
    // only thing that can redden it is the recheck this test is about.
    fs::write(
        base.join(".host-software"),
        format!("[software \"demo\"]\n\turl = {}\n\tpin = {pin}\n", src.to_string_lossy()),
    )
    .unwrap();
    // As the real host does: the materialized worktrees are local, not recorded.
    fs::write(base.join(".gitignore"), "/software/\n.host-envhash\n").unwrap();
    assert_eq!(run(&["software", "--materialize", &dir]).0, 0, "the component materializes");
    fs::write(
        base.join(".host-lifecycle-receipts"),
        "[receipt \"verify\"]\n    disposition = done\n    evidence = gate sweep green\n    tool = host-lifecycle@0.45.1\n    recorded = 2026-07-27\n",
    )
    .unwrap();

    // A tree whose references all resolve: the receipt stands.
    fs::write(base.join("PLAN.md"), "# P\n\n[plan/0074](plan/0074-materialize/README.md)\n").unwrap();
    commit_all(&base);
    let (code, text) = run(&["software", "--check", &dir]);
    assert!(
        text.contains("phase verify") && !text.contains("recheck FAILED"),
        "a resolving tree keeps its receipt: {text}"
    );
    assert_eq!(code, 0, "and the gate is green: {text}");

    // Now a dead pointer in a recorded document.
    fs::write(base.join("PLAN.md"), "# P\n\nsuperseded by plan/0099\n").unwrap();
    commit_all(&base);
    let (code, text) = run(&["software", "--check", &dir]);
    assert!(
        text.contains("recheck FAILED, re-opened"),
        "the manifest's recheck ran and the receipt re-opened: {text}"
    );
    assert_ne!(code, 0, "and the gate is red: {text}");
    let _ = fs::remove_dir_all(&base);
    let _ = fs::remove_dir_all(&outer);
}

/// A flag the verb does not declare is refused, and nothing happens.
///
/// `--dry-run` is not a flag of `receipt --record`. It was silently dropped, the
/// command ran to completion, and a real receipt landed in the append-only log from
/// an invocation meant as a rehearsal. An ignored flag means the caller asked for
/// something the tool did not do and did not say so.
///
/// Both halves are asserted, because the exit code alone would not have caught it:
/// the run must refuse, AND the file it would have written must be byte-identical.
#[test]
fn an_undeclared_flag_refuses_and_writes_nothing() {
    let base = fixture("undeclared-flag");
    let receipts = base.join(RECEIPTS);
    fs::write(&receipts, "[receipt \"release\" \"seed\"]\n    disposition = done\n").unwrap();
    let before = fs::read_to_string(&receipts).unwrap();

    let (code, out) = run(&[
        "receipt", "--record", "release", "--component", "seed", "--disposition", "done",
        "--evidence", "v1.0.0@abc", "--dry-run", base.to_str().unwrap(),
    ]);
    assert_eq!(code, 2, "an undeclared flag is a usage error, not a warning: {out}");
    assert!(out.contains("unknown flag `--dry-run`"), "the message names the flag: {out}");
    assert!(out.contains("--evidence"), "and names what the verb does declare: {out}");
    assert_eq!(fs::read_to_string(&receipts).unwrap(), before, "a refused run writes nothing");
    let _ = fs::remove_dir_all(&base);
}

/// The refusal is the verb's, not one verb's. Each of these swallowed an unknown
/// flag before; a caller could mistype any of them and be told nothing.
#[test]
fn every_arg_parser_refuses_an_undeclared_flag() {
    let base = fixture("undeclared-flag-verbs");
    let d = base.to_str().unwrap();
    for args in [
        vec!["entrance", "--check", "--nope", d],
        vec!["tasks", "--check", "--nope", d],
        vec!["release", "--next", "host-lint", "--nope", d],
        vec!["release", "--record", "x", "--skip", "call/0001", "--nope", d],
        vec!["upgrade", "--next", "--nope", d],
    ] {
        let (code, out) = run(&args);
        assert_eq!(code, 2, "{args:?} must refuse `--nope`, got {code}: {out}");
        assert!(out.contains("--nope"), "{args:?} must name the flag: {out}");
    }
    let _ = fs::remove_dir_all(&base);
}

// plan/0084: the accepted citation is disclosed as a count on every exit and
// never gates, so a tree whose cross-project citations are its only story is
// clean, and a dead pointer still gates beside the count.
#[test]
fn the_gate_discloses_citations_without_gating_on_them() {
    let base = refs_fixture("citation-gate");
    let dir = base.to_string_lossy().to_string();
    // A remote makes the local slug known, so a link to ANOTHER repository's
    // register is foreign by comparison and not by default.
    git(&base, &["remote", "add", "origin", "https://github.com/connollydavid/host-lifecycle"]);
    fs::write(
        base.join("PLAN.md"),
        "# P\n\nRecorded as [agentic-host plan/0080](https://github.com/connollydavid/agentic-host/blob/main/plan/0080-commit-message-faults/README.md).\n",
    )
    .unwrap();
    commit_all(&base);

    let (gate, gate_text) = run(&["refs", "--gate", &dir]);
    assert_eq!(gate, 0, "a citation never gates: {gate_text}");
    assert!(
        gate_text.contains("1 citation(s) of another project's register accepted on link form"),
        "the count is disclosed: {gate_text}"
    );
    assert!(!gate_text.contains("agentic-host/blob"), "and never enumerated: {gate_text}");

    let (sweep, sweep_text) = run(&["refs", "--check", &dir]);
    assert_eq!(sweep, 0, "the sweep reads the same tree the same way: {sweep_text}");
    assert!(sweep_text.contains("accepted on link form"), "{sweep_text}");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn the_check_counts_citations_on_every_exit() {
    let base = refs_fixture("citation-every-exit");
    let dir = base.to_string_lossy().to_string();
    git(&base, &["remote", "add", "origin", "https://github.com/connollydavid/host-lifecycle"]);
    fs::write(
        base.join("PLAN.md"),
        "# P\n\n[agentic-host plan/0080](https://github.com/connollydavid/agentic-host/blob/main/plan/0080-commit-message-faults/README.md), and a dead one: plan/0099.\n",
    )
    .unwrap();
    commit_all(&base);

    // The dead pointer gates and the citation is counted on the same verdict:
    // one exit, both facts, neither silent.
    let (code, text) = run(&["refs", "--check", &dir]);
    assert_eq!(code, 1, "the dead pointer still gates: {text}");
    assert!(text.contains("DEAD"), "{text}");
    assert!(text.contains("1 citation(s)"), "the count rides along: {text}");
    let _ = fs::remove_dir_all(&base);
}

// plan/0085: the declared active corpus. Inside the declaration a warning is a
// flag; outside it today's tiers stand; the census counts non-ASCII bytes and
// gates nothing; a declared file that is absent is a hole, never a smaller
// corpus; and a declaration that cannot be read fails closed.
fn prose_fixture(name: &str, corpus: Option<&str>) -> std::path::PathBuf {
    let base = fixture(name);
    git(&base, &["init", "-q", "-b", "main"]);
    git(&base, &["config", "user.email", "t@t"]);
    git(&base, &["config", "user.name", "t"]);
    match corpus {
        Some(list) => fs::write(
            base.join(".host"),
            format!("template = \"t\"\nname = \"t\"\nactive-corpus = {list}\n"),
        )
        .unwrap(),
        None => fs::write(base.join(".host"), "template = \"t\"\nname = \"t\"\n").unwrap(),
    }
    base
}

#[test]
fn the_declared_corpus_escalates_a_warning_to_a_flag() {
    let base = prose_fixture("active-escalate", Some(".host-corpus"));
    let dir = base.to_string_lossy().to_string();
    fs::write(base.join(".host-corpus"), "doc.md\n").unwrap();
    fs::write(base.join("doc.md"), "# T\n\nWe shipped the feature \u{2014} and it works.\n").unwrap();
    commit_all(&base);

    let (code, text) = run(&["prose", &dir]);
    assert_eq!(code, 1, "the strict tier flags what the engine would advise: {text}");
    assert!(text.contains("strict: declared active corpus"), "the verdict names the escalation: {text}");
    assert!(!text.contains("warning:"), "the escalated trope is not advised anywhere: {text}");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn an_undeclared_file_keeps_its_advisory_tier() {
    let base = prose_fixture("active-undeclared", Some(".host-corpus"));
    let dir = base.to_string_lossy().to_string();
    fs::write(base.join(".host-corpus"), "other.md\n").unwrap();
    fs::write(base.join("other.md"), "# O\n\nPlain authored prose.\n").unwrap();
    fs::write(base.join("doc.md"), "# T\n\nWe shipped the feature \u{2014} and it works.\n").unwrap();
    commit_all(&base);

    let (code, text) = run(&["prose", &dir]);
    assert_eq!(code, 3, "outside the declaration the trope advises: {text}");
    assert!(text.contains("warning:"), "the advisory tier is unchanged: {text}");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn the_census_discloses_non_ascii_without_flagging_it() {
    let base = prose_fixture("active-census", Some(".host-corpus"));
    let dir = base.to_string_lossy().to_string();
    fs::write(base.join(".host-corpus"), "doc.md\n").unwrap();
    fs::write(base.join("doc.md"), "# T\n\nChinese: \u{83DC}\u{4E39} and IPA /l\u{025B}m/ stay measured.\n").unwrap();
    commit_all(&base);

    let (code, text) = run(&["prose", &dir]);
    assert_eq!(code, 0, "script is never a violation: {text}");
    assert!(text.contains("prose: clean"), "the verdict is clean: {text}");
    assert!(text.contains("census:"), "the census discloses the bytes: {text}");
    assert!(text.contains("never on script"), "and says what it does not do: {text}");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn a_missing_declared_file_is_a_violation_never_a_smaller_corpus() {
    let base = prose_fixture("active-missing", Some(".host-corpus"));
    let dir = base.to_string_lossy().to_string();
    fs::write(base.join(".host-corpus"), "doc.md\nabsent.md\n").unwrap();
    fs::write(base.join("doc.md"), "# T\n\nPlain authored prose.\n").unwrap();
    commit_all(&base);

    let (code, text) = run(&["prose", &dir]);
    assert_eq!(code, 1, "the declaration named it, so its absence gates: {text}");
    assert!(
        text.contains("declared in the active corpus and absent"),
        "naming the hole: {text}"
    );
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn an_unreadable_declaration_fails_closed() {
    let base = prose_fixture("active-failclosed", Some("absent-list.md"));
    let dir = base.to_string_lossy().to_string();
    fs::write(base.join("doc.md"), "# T\n\nPlain authored prose.\n").unwrap();
    commit_all(&base);

    let (code, text) = run(&["prose", &dir]);
    assert_eq!(code, 2, "a named list that cannot be read is a failure, not silence: {text}");
    assert!(text.contains("cannot be read"), "{text}");
    let _ = fs::remove_dir_all(&base);
}

// The strict tier never trades coverage for a verdict: a declared file the walk
// cannot read is fail-closed, the same hole-in-the-corpus rule the record sweep
// carries, applied to the declaration.
#[cfg(unix)]
#[test]
fn an_unreadable_declared_file_gates() {
    let base = prose_fixture("active-unreadable", Some(".host-corpus"));
    let dir = base.to_string_lossy().to_string();
    fs::write(base.join(".host-corpus"), "doc.md\n").unwrap();
    fs::write(base.join("doc.md"), "# T\n\nPlain authored prose.\n").unwrap();
    commit_all(&base);
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(base.join("doc.md"), fs::Permissions::from_mode(0o000)).unwrap();

    let (code, text) = run(&["prose", &dir]);
    assert_eq!(code, 2, "an unread declared file is a hole, never a skip: {text}");
    fs::set_permissions(base.join("doc.md"), fs::Permissions::from_mode(0o644)).unwrap();
    let _ = fs::remove_dir_all(&base);
}

// `memory` takes the project directory by flag alone, so a positional one is
// refused: dropped in silence, the read would answer from the working
// directory and pass for the project that was named.
#[test]
fn memory_refuses_a_positional_project_directory() {
    let base = fixture("memory-positional");
    let dir = base.to_string_lossy().to_string();
    fs::write(base.join("MEMORY.md"), "- 2026-12-16 — **Fixture entry.** Body.\n").unwrap();

    let (code, text) = run(&["memory", "index", "--dir", &dir]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("Fixture entry."), "--dir reads the named project: {text}");
    let (code, text) = run(&["memory", "index", &dir]);
    assert_eq!(code, 2, "a positional directory is refused, not ignored: {text}");
    assert!(text.contains("--dir"), "the remedy is named: {text}");
    let (code, text) = run(&["memory", "read", "some-id", &dir]);
    assert_eq!(code, 2, "read takes one positional, the id: {text}");
    let _ = fs::remove_dir_all(&base);
}
