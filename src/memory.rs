//! The host-* per-user memory store (plan/0073).
//!
//! Markdown-per-entry storage at `~/.host-memory/<project>/`, with a
//! `MEMORY.md` index and `[[slug]]` cross-entry links. The repo `MEMORY.md`
//! is the append-only tier (governed by the manual (AGENTS.md) section 6, read elsewhere);
//! this module owns the editable per-user tier that `host-lifecycle dream`
//! audits and that the MCP `memory_*` tools (plan/0065 + plan/0073) read and
//! write.
//!
//! Format (the methodology's own; spine doctrine lands at plan/0073
//! #write-spine-doctrine):
//!
//! ```text
//! ~/.host-memory/<encoded-cwd>/
//!   MEMORY.md                  # the index: one bullet per entry
//!   <slug>.md                  # one markdown file per memory entry
//!   ...
//! ```
//!
//! Each entry file is YAML frontmatter + free-form markdown body:
//!
//! ```text
//! ---
//! description: <one-line summary; what recall keys on>
//! type: feedback | fact | workaround | state
//! created: YYYY-MM-DD
//! last_edited: YYYY-MM-DD
//! superseded_by: <slug or empty>
//! ---
//!
//! <body>
//! ```
//!
//! The index is one bullet per entry: `- [<Title>](<slug>.md): <description>`.
//! Title and slug may coincide; the description mirrors the frontmatter line
//! so recall and index agree.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The entry's class, mirroring the prose taxonomy the audit and the cast
/// review settle on. `Feedback` is the operator-preference / correction class;
/// `Fact` is durable measured lore; `Workaround` is a fix-of-the-moment (the
/// detector that distinguishes it from `Fact` is `workaround-vs-plan`);
/// `State` is a snapshot that may go stale (the detector `stale-state-over
/// -lore` keeps the durable bits when the state flips).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryType {
    Feedback,
    Fact,
    Workaround,
    State,
}

impl EntryType {
    pub fn as_str(&self) -> &'static str {
        match self {
            EntryType::Feedback => "feedback",
            EntryType::Fact => "fact",
            EntryType::Workaround => "workaround",
            EntryType::State => "state",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim() {
            "feedback" => Ok(EntryType::Feedback),
            "fact" => Ok(EntryType::Fact),
            "workaround" => Ok(EntryType::Workaround),
            "state" => Ok(EntryType::State),
            other => Err(format!("unknown entry type: {other}")),
        }
    }
}

/// One memory entry, in either store. The structural fields mirror the
/// Allium spec; the audit populates the detector-precondition booleans from
/// the entry's content and the rest of the store, and the dream rule set
/// fires when they hold. The store layer itself does not compute them.
///
/// Dates are `YYYY-MM-DD` strings (parsed/validated on read; no chrono dep,
/// matching the rest of host-lifecycle's date-via-Hinnant discipline).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryEntry {
    pub slug: String,
    pub description: String,
    pub body: String,
    pub entry_type: EntryType,
    pub created: String,
    pub last_edited: String,
    pub superseded_by: String,
}

impl MemoryEntry {
    /// Render the entry as the on-disk markdown file (YAML frontmatter + body).
    pub fn render(&self) -> String {
        let mut s = String::new();
        s.push_str("---\n");
        s.push_str(&format!("description: {}\n", yaml_escape(&self.description)));
        s.push_str(&format!("type: {}\n", self.entry_type.as_str()));
        s.push_str(&format!("created: {}\n", self.created));
        s.push_str(&format!("last_edited: {}\n", self.last_edited));
        s.push_str(&format!(
            "superseded_by: {}\n",
            yaml_escape(&self.superseded_by)
        ));
        s.push_str("---\n\n");
        s.push_str(&self.body);
        if !self.body.ends_with('\n') {
            s.push('\n');
        }
        s
    }

    /// Parse an entry from its on-disk markdown file content.
    pub fn parse(slug: &str, content: &str) -> Result<Self, String> {
        let (frontmatter, body) = split_frontmatter(content)
            .ok_or_else(|| format!("entry {slug}: missing YAML frontmatter"))?;
        let map = parse_frontmatter(frontmatter);
        let description = map
            .get("description")
            .cloned()
            .unwrap_or_default()
            .trim_matches('"')
            .to_string();
        let entry_type = EntryType::parse(
            map.get("type").map(|s| s.as_str()).unwrap_or("fact"),
        )?;
        let created = parse_date(map.get("created").map(|s| s.as_str()).unwrap_or(""))?;
        let last_edited = parse_date(map.get("last_edited").map(|s| s.as_str()).unwrap_or(""))?;
        let superseded_by = map
            .get("superseded_by")
            .cloned()
            .unwrap_or_default()
            .trim_matches('"')
            .to_string();
        Ok(MemoryEntry {
            slug: slug.to_string(),
            description,
            body: body.trim_start_matches('\n').to_string(),
            entry_type,
            created,
            last_edited,
            superseded_by,
        })
    }
}

/// A handle to a per-user memory store at `<root>/<encoded-cwd>/`. `root` is
/// `~/.host-memory` by default; tests pass a tmp dir. The handle is cheap to
/// clone; all state is on disk.
#[derive(Clone, Debug)]
pub struct MemoryStore {
    dir: PathBuf,
}

impl MemoryStore {
    /// Open (or conceptually create-on-first-write) the store for `project_cwd`
    /// under `root`. The directory and the index file are not materialized
    /// until the first write; a read over an absent store returns an empty
    /// entry list.
    pub fn open(root: &Path, project_cwd: &Path) -> Result<Self, String> {
        let encoded = encode_cwd(project_cwd);
        let dir = root.join(encoded);
        Ok(MemoryStore { dir })
    }

    /// The store's directory on disk (lazily materialized).
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Whether the store is initialized on this machine: the index file
    /// exists. A bare directory is not an initialized store, so a stray
    /// `mkdir` cannot mint the tier marker (the call/0045 anti-gaming bar).
    pub fn initialized(&self) -> bool {
        self.index_path().exists()
    }

    /// List every entry, read from the index. Entries whose file is missing
    /// (the index/entry divergence failure mode) are skipped with a recorded
    /// dangling pointer; the dream audit catches them separately via
    /// `LinkRef.resolves = false`.
    pub fn list(&self) -> Result<Vec<MemoryEntry>, String> {
        let Some(index) = self.read_index()? else {
            return Ok(Vec::new());
        };
        let mut out = Vec::with_capacity(index.len());
        for line in &index {
            if let Ok(entry) = self.read(&line.slug) {
                out.push(entry);
            }
        }
        Ok(out)
    }

    /// Read one entry by slug. Errors if the file is missing or malformed.
    pub fn read(&self, slug: &str) -> Result<MemoryEntry, String> {
        let path = self.entry_path(slug);
        let content = fs::read_to_string(&path).map_err(|e| format!("read {slug}: {e}"))?;
        MemoryEntry::parse(slug, &content)
    }

    /// Write an entry: serialize to `<slug>.md`, then refresh the index so the
    /// new entry appears (or its description is corrected). Atomic per file:
    /// write to `<slug>.tmp` then rename, so a crash mid-write never leaves a
    /// truncated entry file.
    pub fn write(&self, entry: &MemoryEntry) -> Result<(), String> {
        self.ensure_dir()?;
        let path = self.entry_path(&entry.slug);
        let tmp = path.with_extension("md.tmp");
        let mut f = fs::File::create(&tmp).map_err(|e| format!("write tmp: {e}"))?;
        f.write_all(entry.render().as_bytes())
            .map_err(|e| format!("write tmp: {e}"))?;
        f.sync_all().map_err(|e| format!("sync tmp: {e}"))?;
        drop(f);
        fs::rename(&tmp, &path).map_err(|e| format!("rename: {e}"))?;
        self.upsert_index(entry)
    }

    /// Delete an entry: remove the file, then refresh the index. Idempotent:
    /// a missing file is a no-op.
    pub fn delete(&self, slug: &str) -> Result<(), String> {
        let path = self.entry_path(slug);
        if path.exists() {
            fs::remove_file(&path).map_err(|e| format!("delete {slug}: {e}"))?;
        }
        self.remove_from_index(slug)
    }

    /// Resolve a `[[slug]]` reference: true iff an entry file with that slug
    /// exists in this store. Same-store by format definition (plan/0073 spec,
    /// LinkRef entity); cross-store references are ordinary prose, not links.
    pub fn resolves(&self, target_slug: &str) -> bool {
        self.entry_path(target_slug).exists()
    }

    fn entry_path(&self, slug: &str) -> PathBuf {
        self.dir.join(format!("{slug}.md"))
    }

    fn ensure_dir(&self) -> Result<(), String> {
        fs::create_dir_all(&self.dir).map_err(|e| format!("mkdir {}: {e}", self.dir.display()))
    }

    fn index_path(&self) -> PathBuf {
        self.dir.join("MEMORY.md")
    }

    fn read_index(&self) -> Result<Option<Vec<IndexLine>>, String> {
        let path = self.index_path();
        if !path.exists() {
            return Ok(None);
        }
        let content = fs::read_to_string(&path).map_err(|e| format!("read index: {e}"))?;
        Ok(Some(parse_index(&content)))
    }

    fn write_index(&self, lines: &[IndexLine]) -> Result<(), String> {
        self.ensure_dir()?;
        let path = self.index_path();
        let tmp = path.with_extension("md.tmp");
        let mut f = fs::File::create(&tmp).map_err(|e| format!("write index tmp: {e}"))?;
        f.write_all(render_index(lines).as_bytes())
            .map_err(|e| format!("write index tmp: {e}"))?;
        f.sync_all().map_err(|e| format!("sync index tmp: {e}"))?;
        drop(f);
        fs::rename(&tmp, &path).map_err(|e| format!("rename index: {e}"))
    }

    fn upsert_index(&self, entry: &MemoryEntry) -> Result<(), String> {
        let mut lines = self.read_index()?.unwrap_or_default();
        let title = derive_title(entry);
        let new_line = IndexLine {
            slug: entry.slug.clone(),
            title,
            description: entry.description.clone(),
        };
        if let Some(slot) = lines.iter_mut().find(|l| l.slug == entry.slug) {
            *slot = new_line;
        } else {
            lines.push(new_line);
            lines.sort_by(|a, b| a.slug.cmp(&b.slug));
        }
        self.write_index(&lines)
    }

    fn remove_from_index(&self, slug: &str) -> Result<(), String> {
        let mut lines = self.read_index()?.unwrap_or_default();
        let before = lines.len();
        lines.retain(|l| l.slug != slug);
        if lines.len() == before {
            return Ok(());
        }
        self.write_index(&lines)
    }
}

/// One summary from a memory index: the fields recall keys on, plus the
/// on-disk size so a caller can choose a bounded read. The body is not read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemorySummary {
    pub slug: String,
    pub title: String,
    pub description: String,
    pub bytes: usize,
}

/// One page of a listing. `next` is the cursor to start after the items;
/// `None` means the listing ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<String>,
}

/// One bounded slice of an entry. `next` is the byte offset to continue
/// from, and is `None` when the slice reaches the end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemorySlice {
    pub text: String,
    pub offset: usize,
    pub total: usize,
    pub next: Option<usize>,
}

/// Slice `s` at `offset` for at most `limit` bytes without splitting a UTF-8
/// code point. A limit smaller than one code point still returns one.
pub fn slice_text(s: &str, offset: usize, limit: usize) -> MemorySlice {
    let total = s.len();
    let start = boundary_at_or_before(s, offset.min(total));
    let mut end = boundary_at_or_before(s, (start.saturating_add(limit)).min(total));
    if end <= start && start < total {
        end = s[start..]
            .char_indices()
            .nth(1)
            .map(|(i, _)| start + i)
            .unwrap_or(total);
    }
    MemorySlice {
        text: s[start..end].to_string(),
        offset: start,
        total,
        next: if end < total { Some(end) } else { None },
    }
}

fn boundary_at_or_before(s: &str, mut i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

impl MemoryStore {
    /// List index summaries, `limit` per page, starting after `cursor` (a
    /// slug). The entry body is not read: only the index and each file's
    /// size. The index is sorted by slug, so a cursor is stable across
    /// additions.
    pub fn list_page(
        &self,
        limit: usize,
        cursor: Option<&str>,
        query: Option<&str>,
    ) -> Result<Page<MemorySummary>, String> {
        let mut lines = self.read_index()?.unwrap_or_default();
        lines.sort_by(|a, b| a.slug.cmp(&b.slug));
        let filtered: Vec<&IndexLine> = lines
            .iter()
            .filter(|l| match cursor {
                Some(c) => l.slug.as_str() > c,
                None => true,
            })
            .filter(|l| match query {
                Some(q) => {
                    let q = q.to_lowercase();
                    l.slug.to_lowercase().contains(&q)
                        || l.title.to_lowercase().contains(&q)
                        || l.description.to_lowercase().contains(&q)
                }
                None => true,
            })
            .collect();
        let limit = limit.clamp(1, 200);
        let end = limit.min(filtered.len());
        let items: Vec<MemorySummary> = filtered[..end]
            .iter()
            .map(|l| {
                let bytes = fs::metadata(self.entry_path(&l.slug))
                    .map(|m| m.len() as usize)
                    .unwrap_or(0);
                MemorySummary {
                    slug: l.slug.clone(),
                    title: l.title.clone(),
                    description: l.description.clone(),
                    bytes,
                }
            })
            .collect();
        let next = if end < filtered.len() {
            Some(filtered[end - 1].slug.clone())
        } else {
            None
        };
        Ok(Page { items, next })
    }

    /// Read one entry as a bounded slice. A page never splits a code point;
    /// `next` carries the offset to continue from.
    pub fn read_slice(&self, slug: &str, offset: usize, limit: usize) -> Result<MemorySlice, String> {
        let content = fs::read_to_string(self.entry_path(slug))
            .map_err(|e| format!("read {slug}: {e}"))?;
        Ok(slice_text(&content, offset, limit))
    }
}

/// The repo `MEMORY.md` log: append-only, one bullet per entry. The log is
/// read whole (it is small on disk) but only a bounded page leaves the
/// process. The cursor is an entry id, or `<id>@<offset>` inside a large
/// entry, so a page walk is stable while new entries prepend at the head.
pub struct MemoryLog {
    content: String,
    entries: Vec<LogEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    pub id: String,
    pub date: String,
    pub title: String,
    pub bytes: usize,
    pub start: usize,
    pub end: usize,
}

impl MemoryLog {
    /// Open the log at `path`. A missing file is an empty log, not an error:
    /// a project that has never recorded memory has nothing to page.
    pub fn open(path: &Path) -> Result<Self, String> {
        let content = match fs::read_to_string(path) {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("read {}: {e}", path.display())),
        };
        let entries = parse_log_entries(&content);
        Ok(MemoryLog { content, entries })
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// List entry summaries, `limit` per page, starting after `cursor` (an
    /// entry id). `next` is the last id returned.
    pub fn index_page(
        &self,
        limit: usize,
        cursor: Option<&str>,
        query: Option<&str>,
    ) -> Result<Page<LogEntry>, String> {
        let from = match cursor {
            Some(c) => {
                let base = c.split('@').next().unwrap_or(c);
                match self.entries.iter().position(|e| e.id == base) {
                    Some(i) => i + 1,
                    None => return Err(format!("stale cursor {c:?}: re-run the index")),
                }
            }
            None => 0,
        };
        let q = query.map(str::to_lowercase);
        let filtered: Vec<&LogEntry> = self.entries[from..]
            .iter()
            .filter(|e| match &q {
                Some(q) => {
                    e.title.to_lowercase().contains(q)
                        || e.date.contains(q.as_str())
                        || e.id.contains(q.as_str())
                }
                None => true,
            })
            .collect();
        let limit = limit.clamp(1, 200);
        let end = limit.min(filtered.len());
        let next = if end < filtered.len() {
            Some(filtered[end - 1].id.clone())
        } else {
            None
        };
        Ok(Page {
            items: filtered[..end].iter().map(|e| (*e).clone()).collect(),
            next,
        })
    }

    /// Read a bounded page starting at `cursor` (an entry id or
    /// `<id>@<offset>`). `next` continues inside the entry when the page
    /// stops there, else it names the next entry.
    pub fn read_page(&self, cursor: Option<&str>, limit: usize) -> Result<Page<String>, String> {
        let limit = limit.clamp(1, 32768);
        let (id, offset) = match cursor {
            Some(c) => match c.split_once('@') {
                Some((id, off)) => (
                    id.to_string(),
                    off.parse::<usize>()
                        .map_err(|_| format!("bad cursor offset in {c:?}"))?,
                ),
                None => (c.to_string(), 0),
            },
            None => match self.entries.first() {
                Some(e) => (e.id.clone(), 0),
                None => return Ok(Page { items: Vec::new(), next: None }),
            },
        };
        let idx = self
            .entries
            .iter()
            .position(|e| e.id == id)
            .ok_or_else(|| format!("stale cursor {id:?}: re-run the index"))?;
        let entry = &self.entries[idx];
        let start = entry.start.saturating_add(offset).min(entry.end);
        let mut end = (start + limit).min(entry.end);
        end = boundary_at_or_before(&self.content, end);
        if end <= start && start < entry.end {
            end = self.content[start..]
                .char_indices()
                .nth(1)
                .map(|(i, _)| start + i)
                .unwrap_or(entry.end);
        }
        let text = self.content[start..end].to_string();
        let next = if end < entry.end {
            Some(format!("{id}@{}", end - entry.start))
        } else {
            self.entries.get(idx + 1).map(|e| e.id.clone())
        };
        Ok(Page {
            items: vec![text],
            next,
        })
    }

    /// Read one entry by id, bounded by `offset` and `limit`.
    pub fn read_entry(&self, id: &str, offset: usize, limit: usize) -> Result<MemorySlice, String> {
        let entry = self
            .entries
            .iter()
            .find(|e| e.id == id)
            .ok_or_else(|| format!("no repo entry {id:?}: re-run the index"))?;
        let text = &self.content[entry.start..entry.end];
        Ok(slice_text(text, offset, limit))
    }
}

/// Split the log into entries. An entry starts at a top-level bullet (`- `),
/// at a line that opens with a date, or at a markdown heading, and runs to the
/// next start, so a headed section is its own entry and never pads the bullet
/// above it. An undated bullet takes the date of the heading it sits under,
/// when that heading leads with one.
fn parse_log_entries(content: &str) -> Vec<LogEntry> {
    let mut starts: Vec<(usize, String)> = Vec::new();
    let mut section_date = String::new();
    let mut pos = 0usize;
    for line in content.split_inclusive('\n') {
        if let Some(text) = heading_text(line) {
            section_date = leading_date(text).unwrap_or("").to_string();
            starts.push((pos, section_date.clone()));
        } else if let Some(rest) = line.strip_prefix("- ") {
            let date = leading_date(rest).unwrap_or(&section_date).to_string();
            starts.push((pos, date));
        } else if let Some(date) = leading_date(line) {
            starts.push((pos, date.to_string()));
        }
        pos += line.len();
    }
    let mut seen = BTreeMap::<String, usize>::new();
    let mut out = Vec::with_capacity(starts.len());
    for (i, (start, date)) in starts.iter().enumerate() {
        let start = *start;
        let end = starts.get(i + 1).map(|s| s.0).unwrap_or(content.len());
        let first = content[start..end].lines().next().unwrap_or("");
        let hash = format!("{:016x}", fnv1a(first));
        let n = seen.entry(hash.clone()).or_insert(0);
        let id = if *n == 0 {
            hash
        } else {
            format!("{hash}-{n}")
        };
        *n += 1;
        out.push(LogEntry {
            id,
            date: date.clone(),
            title: log_title(first),
            bytes: end - start,
            start,
            end,
        });
    }
    out
}

/// The text of a markdown heading line (one to six `#` and a space). A line
/// such as `#63 shipped` is prose that opens with an issue number.
fn heading_text(line: &str) -> Option<&str> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    ((1..=6).contains(&hashes) && line[hashes..].starts_with(' ')).then(|| line[hashes..].trim())
}

/// A leading `YYYY-MM-DD`.
fn leading_date(s: &str) -> Option<&str> {
    let d = s.get(..10)?;
    d.bytes()
        .enumerate()
        .all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() })
        .then_some(d)
}

/// The summary title: the bold lead when the entry opens with one, else a
/// heading's text, else the first 80 characters, each without the marker and
/// without a leading date (the index prints the date in its own field).
fn log_title(first: &str) -> String {
    let (text, heading) = match heading_text(first) {
        Some(t) => (t, true),
        None => (first.strip_prefix("- ").unwrap_or(first).trim(), false),
    };
    let text = match leading_date(text) {
        Some(d) => text[d.len()..].trim_start_matches([' ', '—', '–', '-', ':']),
        None => text,
    };
    if let Some(inner) = text.strip_prefix("**") {
        if let Some(close) = inner.find("**") {
            return inner[..close].trim().to_string();
        }
    }
    if heading {
        return text.to_string();
    }
    text.chars().take(80).collect::<String>().trim_end().to_string()
}

fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// One index line: the slug, the link title, and the description (mirrors the
/// frontmatter `description:` so recall and the index agree).
#[derive(Clone, Debug, PartialEq, Eq)]
struct IndexLine {
    slug: String,
    title: String,
    description: String,
}

/// `- [<Title>](<slug>.md): <description>` per entry, sorted by slug.
fn render_index(lines: &[IndexLine]) -> String {
    let mut s = String::from("# memory index — one bullet per entry.\n\n");
    for l in lines {
        s.push_str(&format!("- [{}]({}.md): {}\n", l.title, l.slug, l.description));
    }
    s
}

fn parse_index(content: &str) -> Vec<IndexLine> {
    let mut out = Vec::new();
    for line in content.lines() {
        let t = line.trim();
        // - [Title](slug.md): description
        let Some(rest) = t.strip_prefix("- [") else {
            continue;
        };
        let Some(close_bracket) = rest.find("](") else {
            continue;
        };
        let title = rest[..close_bracket].to_string();
        let after_link = &rest[close_bracket + "](".len()..];
        let Some(close_paren) = after_link.find(')') else {
            continue;
        };
        let link = &after_link[..close_paren];
        let slug = link.strip_suffix(".md").unwrap_or(link).to_string();
        let description = after_link[close_paren + 1..]
            .trim_start_matches(':')
            .trim()
            .to_string();
        out.push(IndexLine {
            slug,
            title,
            description,
        });
    }
    out
}

/// `<cwd with every '/' replaced by '-'>` (claude-style encoding). An empty
/// cwd yields empty, which the caller should reject.
pub fn encode_cwd(cwd: &Path) -> String {
    cwd.to_string_lossy().replace('/', "-")
}

fn derive_title(entry: &MemoryEntry) -> String {
    // The first non-empty line of the body, stripped of leading markdown
    // markers; falls back to the slug if the body is empty.
    for line in entry.body.lines() {
        let t = line.trim_start_matches('#').trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    entry.slug.clone()
}

fn yaml_escape(s: &str) -> String {
    // YAML plain scalar: quote if it contains a colon, an em-dash, or leading
    // quote; otherwise leave bare. Empty string stays empty.
    if s.is_empty() {
        return String::new();
    }
    if s.contains(':') || s.contains('"') || s.contains('—') || s.starts_with('\'') {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        s.to_string()
    }
}

fn split_frontmatter(content: &str) -> Option<(&str, &str)> {
    let content = content.strip_prefix("---\n")?;
    let end = content.find("\n---\n")?;
    Some((&content[..end], &content[end + "\n---\n".len()..]))
}

fn parse_frontmatter(block: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in block.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        map.insert(k.trim().to_string(), v.trim().to_string());
    }
    map
}

fn parse_date(s: &str) -> Result<String, String> {
    let s = s.trim().trim_matches('"');
    if s.is_empty() {
        return Ok(crate::today());
    }
    validate_ymd(s)?;
    Ok(s.to_string())
}

fn validate_ymd(s: &str) -> Result<(), String> {
    let mut parts = s.split('-');
    let y = parts.next().ok_or("year")?;
    let m = parts.next().ok_or("month")?;
    let d = parts.next().ok_or("day")?;
    if parts.next().is_some() {
        return Err(format!("date {s:?}: extra components"));
    }
    let y: i32 = y
        .parse()
        .map_err(|_| format!("date {s:?}: year not a number"))?;
    let m: u32 = m
        .parse()
        .map_err(|_| format!("date {s:?}: month not a number"))?;
    let d: u32 = d
        .parse()
        .map_err(|_| format!("date {s:?}: day not a number"))?;
    if !(1..=9999).contains(&y) {
        return Err(format!("date {s:?}: year out of range"));
    }
    if !(1..=12).contains(&m) {
        return Err(format!("date {s:?}: month out of range"));
    }
    if !(1..=31).contains(&d) {
        return Err(format!("date {s:?}: day out of range"));
    }
    Ok(())
}

/// `host-lifecycle memory <index|read>`: the CLI face of the paging functions
/// the MCP tools call. One implementation, two surfaces.
pub fn command(args: &[String]) {
    let mut sub: Option<String> = None;
    let mut dir = PathBuf::from(".");
    let mut source = String::from("repo");
    let mut limit: Option<usize> = None;
    let mut cursor: Option<String> = None;
    let mut query: Option<String> = None;
    let mut offset: usize = 0;
    let mut positional: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "index" | "read" => sub = Some(args[i].clone()),
            "--source" => {
                i += 1;
                source = args.get(i).cloned().unwrap_or_default();
            }
            "--limit" => {
                i += 1;
                limit = args.get(i).and_then(|s| s.parse::<usize>().ok());
            }
            "--cursor" => {
                i += 1;
                cursor = args.get(i).cloned();
            }
            "--query" => {
                i += 1;
                query = args.get(i).cloned();
            }
            "--offset" => {
                i += 1;
                offset = args.get(i).and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
            }
            "--dir" => {
                i += 1;
                dir = PathBuf::from(args.get(i).cloned().unwrap_or_else(|| ".".into()));
            }
            other if other.starts_with("--") => {
                eprintln!("memory: unknown flag {other}");
                usage();
                std::process::exit(2);
            }
            other => positional.push(other.to_string()),
        }
        i += 1;
    }
    let Some(sub) = sub else {
        usage();
        std::process::exit(2);
    };
    // The project directory is always `--dir`: a positional one is refused,
    // never dropped in silence while the working directory is read instead.
    let allowed = usize::from(sub == "read");
    if positional.len() > allowed {
        eprintln!(
            "memory: unexpected argument `{}`; the project directory is --dir <dir>",
            positional[allowed]
        );
        usage();
        std::process::exit(2);
    }
    let result = match sub.as_str() {
        "index" => memory_index(&dir, &source, limit.unwrap_or(20), cursor.as_deref(), query.as_deref()),
        "read" => memory_read(
            &dir,
            &source,
            positional.first().map(String::as_str),
            cursor.as_deref(),
            offset,
            limit.unwrap_or(8192),
        ),
        _ => unreachable!(),
    };
    match result {
        Ok(text) => println!("{text}"),
        Err(e) => {
            eprintln!("memory {sub}: {e}");
            std::process::exit(1);
        }
    }
}

/// One page of summaries as both surfaces print it: a line per entry and a
/// `next:` line when more follow. `source` is `repo` (the project's
/// `MEMORY.md`, the default on both surfaces) or `per-user`.
pub fn memory_index(
    dir: &Path,
    source: &str,
    limit: usize,
    cursor: Option<&str>,
    query: Option<&str>,
) -> Result<String, String> {
    if source == "repo" {
        let log = MemoryLog::open(&dir.join("MEMORY.md"))?;
        let page = log.index_page(limit, cursor, query)?;
        if page.items.is_empty() {
            return Ok("(no repo memory entries)".to_string());
        }
        let mut out = String::new();
        for e in &page.items {
            let date = if e.date.is_empty() { "(undated)" } else { &e.date };
            out.push_str(&format!(
                "- {date} — {} ({} bytes) id={}\n",
                e.title, e.bytes, e.id
            ));
        }
        if let Some(n) = &page.next {
            out.push_str(&format!("next: {n}\n"));
        }
        return Ok(out);
    }
    let store = per_user_store(dir, source)?;
    let page = store.list_page(limit, cursor, query)?;
    if page.items.is_empty() {
        return Ok("(no memory entries)".to_string());
    }
    let mut out = String::new();
    for s in &page.items {
        out.push_str(&format!(
            "- [{}]({}.md): {} ({} bytes)\n",
            s.title, s.slug, s.description, s.bytes
        ));
    }
    if let Some(n) = &page.next {
        out.push_str(&format!("next: {n}\n"));
    }
    Ok(out)
}

/// One bounded read as both surfaces print it. `id` names one entry (a repo
/// id, or a per-user slug), read from `offset` for at most `limit` bytes;
/// without an id, `cursor` walks the repo log a page at a time. An
/// `<id>@<offset>` value is a page cursor wherever it arrives.
pub fn memory_read(
    dir: &Path,
    source: &str,
    id: Option<&str>,
    cursor: Option<&str>,
    offset: usize,
    limit: usize,
) -> Result<String, String> {
    let limit = limit.clamp(1, 32768);
    let id = id.map(str::trim).filter(|s| !s.is_empty());
    if source == "repo" {
        let log = MemoryLog::open(&dir.join("MEMORY.md"))?;
        let (id, cursor) = match id {
            Some(c) if c.contains('@') => (None, Some(c)),
            other => (other, cursor),
        };
        if let Some(id) = id {
            return log.read_entry(id, offset, limit).map(|s| render_slice(&s));
        }
        let page = log.read_page(cursor, limit)?;
        let mut out = page.items.join("");
        if let Some(n) = page.next {
            out.push_str(&format!("\nnext: {n}"));
        }
        return Ok(out);
    }
    let store = per_user_store(dir, source)?;
    let Some(slug) = id else {
        return Err("a per-user read requires a slug".to_string());
    };
    store.read_slice(slug, offset, limit).map(|s| render_slice(&s))
}

fn per_user_store(dir: &Path, source: &str) -> Result<MemoryStore, String> {
    if source != "per-user" {
        return Err(format!("source {source:?} must be repo or per-user"));
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "no HOME set; cannot locate the per-user store".to_string())?;
    MemoryStore::open(&home.join(".host-memory"), dir)
}

fn render_slice(slice: &MemorySlice) -> String {
    let mut out = slice.text.clone();
    if let Some(next) = slice.next {
        out.push_str(&format!("\n[next offset {next} of {} bytes]", slice.total));
    }
    out
}

fn usage() {
    eprintln!("usage: host-lifecycle memory <index|read> [--dir <dir>] [--source repo|per-user] [--limit N] [--cursor C] [--query TEXT] [--offset N]");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tmp_root() -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "host-lifecycle-dream-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0)
        ));
        fs::create_dir_all(&base).unwrap();
        base
    }

    #[test]
    fn encode_cwd_mangles_slashes_to_hyphens() {
        assert_eq!(
            encode_cwd(Path::new("/mnt/c/Users/dconnolly/Development/agentic-host")),
            "-mnt-c-Users-dconnolly-Development-agentic-host"
        );
    }

    #[test]
    fn entry_type_round_trips() {
        for t in [EntryType::Feedback, EntryType::Fact, EntryType::Workaround, EntryType::State] {
            assert_eq!(EntryType::parse(t.as_str()).unwrap(), t);
        }
        assert!(EntryType::parse("nonsense").is_err());
    }

    #[test]
    fn store_write_then_read_round_trips() {
        let root = tmp_root();
        let store = MemoryStore::open(&root, Path::new("/proj/agentic-host")).unwrap();
        let entry = MemoryEntry {
            slug: "github-auth".to_string(),
            description: "push as connollydavid here".to_string(),
            body: "## GitHub auth account\n\nRoute pushes through `gh auth`.\n".to_string(),
            entry_type: EntryType::Feedback,
            created: "2026-07-19".to_string(),
            last_edited: "2026-07-19".to_string(),
            superseded_by: String::new(),
        };
        store.write(&entry).unwrap();
        let read = store.read("github-auth").unwrap();
        assert_eq!(read, entry);
    }

    #[test]
    fn store_index_stays_in_sync_after_writes_and_deletes() {
        let root = tmp_root();
        let store = MemoryStore::open(&root, Path::new("/proj/x")).unwrap();
        let a = MemoryEntry {
            slug: "alpha".to_string(),
            description: "first".to_string(),
            body: "Alpha body.\n".to_string(),
            entry_type: EntryType::Fact,
            created: "2026-07-19".to_string(),
            last_edited: "2026-07-19".to_string(),
            superseded_by: String::new(),
        };
        let b = MemoryEntry {
            slug: "beta".to_string(),
            description: "second".to_string(),
            body: "Beta body.\n".to_string(),
            entry_type: EntryType::Fact,
            created: "2026-07-19".to_string(),
            last_edited: "2026-07-19".to_string(),
            superseded_by: String::new(),
        };
        store.write(&a).unwrap();
        store.write(&b).unwrap();
        let listed = store.list().unwrap();
        assert_eq!(listed.len(), 2);
        // Index is sorted by slug.
        assert_eq!(listed[0].slug, "alpha");
        assert_eq!(listed[1].slug, "beta");

        store.delete("alpha").unwrap();
        let listed = store.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].slug, "beta");
    }

    #[test]
    fn store_resolves_links_within_same_store_only() {
        let root = tmp_root();
        let store = MemoryStore::open(&root, Path::new("/proj/x")).unwrap();
        let entry = MemoryEntry {
            slug: "alpha".to_string(),
            description: "first".to_string(),
            body: "Alpha body. See [[beta]].\n".to_string(),
            entry_type: EntryType::Fact,
            created: "2026-07-19".to_string(),
            last_edited: "2026-07-19".to_string(),
            superseded_by: String::new(),
        };
        store.write(&entry).unwrap();
        // alpha exists; beta does not yet.
        assert!(store.resolves("alpha"));
        assert!(!store.resolves("beta"));
        let beta = MemoryEntry {
            slug: "beta".to_string(),
            description: "second".to_string(),
            body: "Beta body.\n".to_string(),
            entry_type: EntryType::Fact,
            created: "2026-07-19".to_string(),
            last_edited: "2026-07-19".to_string(),
            superseded_by: String::new(),
        };
        store.write(&beta).unwrap();
        assert!(store.resolves("beta"));
    }

    #[test]
    fn store_list_over_absent_dir_returns_empty_not_error() {
        let root = tmp_root();
        let store = MemoryStore::open(&root, Path::new("/never-written")).unwrap();
        assert!(store.list().unwrap().is_empty());
        assert!(store.read("anything").is_err());
    }

    #[test]
    fn entry_render_and_parse_round_trip() {
        let entry = MemoryEntry {
            slug: "test".to_string(),
            description: "a description: with a colon".to_string(),
            body: "## Title\n\nBody text.\n".to_string(),
            entry_type: EntryType::Feedback,
            created: "2026-07-19".to_string(),
            last_edited: "2026-07-19".to_string(),
            superseded_by: "other-slug".to_string(),
        };
        let rendered = entry.render();
        let parsed = MemoryEntry::parse("test", &rendered).unwrap();
        assert_eq!(parsed, entry);
    }

    #[test]
    fn index_parse_handles_the_rendered_form() {
        let lines = vec![
            IndexLine {
                slug: "alpha".to_string(),
                title: "Alpha".to_string(),
                description: "first entry".to_string(),
            },
            IndexLine {
                slug: "beta".to_string(),
                title: "Beta".to_string(),
                description: "second: with colon".to_string(),
            },
        ];
        let rendered = render_index(&lines);
        let parsed = parse_index(&rendered);
        assert_eq!(parsed, lines);
    }

    #[test]
    fn project_encoding_is_path_independent() {
        // The same logical project reaches the same store across runs.
        let a = encode_cwd(Path::new("/mnt/c/Users/me/proj"));
        let b = encode_cwd(Path::new("/mnt/c/Users/me/proj"));
        assert_eq!(a, b);
    }

    #[test]
    fn slice_text_respects_utf8_boundaries_and_returns_next() {
        let s = "a—b—c"; // em dashes are three bytes each
        let first = slice_text(s, 0, 4);
        assert_eq!(first.text, "a—");
        assert_eq!(first.next, Some(4));
        let second = slice_text(s, first.next.unwrap(), 4);
        assert_eq!(second.text, "b—");
        assert_eq!(second.next, Some(8));
        let last = slice_text(s, second.next.unwrap(), 4);
        assert_eq!(last.text, "c");
        assert_eq!(last.next, None);
    }

    #[test]
    fn slice_text_returns_one_codepoint_when_limit_is_tiny() {
        let s = "—x";
        let slice = slice_text(s, 0, 1);
        assert_eq!(slice.text, "—");
        assert_eq!(slice.next, Some(3));
    }

    #[test]
    fn store_list_page_reads_summaries_not_bodies() {
        let root = tmp_root();
        let store = MemoryStore::open(&root, Path::new("/proj/page")).unwrap();
        for (slug, desc) in [("alpha", "first"), ("beta", "second"), ("gamma", "third")] {
            let entry = MemoryEntry {
                slug: slug.to_string(),
                description: desc.to_string(),
                body: format!("Body of {slug}.\n"),
                entry_type: EntryType::Fact,
                created: "2026-12-05".to_string(),
                last_edited: "2026-12-05".to_string(),
                superseded_by: String::new(),
            };
            store.write(&entry).unwrap();
        }
        // A body that is not text at all cannot stop a summary page, which
        // touches only the index and the file size.
        fs::write(store.dir().join("gamma.md"), [0xff, 0xfe, 0xfd]).unwrap();
        assert!(store.read_slice("gamma", 0, 10).is_err(), "the body is unreadable");
        let first = store.list_page(2, None, None).unwrap();
        assert_eq!(first.items.len(), 2);
        assert_eq!(first.items[0].slug, "alpha");
        assert_eq!(first.items[0].description, "first");
        assert_eq!(first.next.as_deref(), Some("beta"));
        let second = store.list_page(2, first.next.as_deref(), None).unwrap();
        assert_eq!(second.items.len(), 1);
        assert_eq!(second.items[0].slug, "gamma");
        assert_eq!(second.items[0].bytes, 3);
        assert_eq!(second.next, None);
    }

    #[test]
    fn store_read_slice_bounds_a_large_entry() {
        let root = tmp_root();
        let store = MemoryStore::open(&root, Path::new("/proj/slice")).unwrap();
        let body = "—".repeat(50);
        let entry = MemoryEntry {
            slug: "big".to_string(),
            description: "big".to_string(),
            body: body.clone(),
            entry_type: EntryType::Fact,
            created: "2026-12-05".to_string(),
            last_edited: "2026-12-05".to_string(),
            superseded_by: String::new(),
        };
        store.write(&entry).unwrap();
        let content = entry.render();
        let start = content.find("———").expect("body present");
        let slice = store.read_slice("big", start, 10).unwrap();
        assert_eq!(slice.text, "———");
        assert_eq!(slice.next, Some(start + 9));
    }

    #[test]
    fn repo_log_parses_entries_and_pages_by_cursor() {
        let log = "# memory\n\n- 2026-12-05 — **First.** Body one.\n  more one.\n\n- 2026-12-04 — **Second.** Body two.\n\n- **Undated.** Body three.\n";
        let parsed = parse_log_entries(log);
        assert_eq!(parsed.len(), 4, "the heading is an entry of its own");
        assert_eq!(parsed[0].title, "memory");
        assert_eq!(parsed[1].date, "2026-12-05");
        assert_eq!(parsed[1].title, "First.");
        assert_eq!(parsed[2].date, "2026-12-04");
        assert_eq!(parsed[3].date, "");
        assert_eq!(parsed[3].title, "Undated.");
    }

    #[test]
    fn repo_log_index_and_read_page_continue_across_entries() {
        let dir = tmp_root();
        let path = dir.join("MEMORY.md");
        fs::write(
            &path,
            "- 2026-12-05 — **First.** Body one.\n\n- 2026-12-04 — **Second.** Body two.\n\n- 2026-12-03 — **Third.** Body three.\n",
        )
        .unwrap();
        let log = MemoryLog::open(&path).unwrap();
        assert_eq!(log.len(), 3);
        let page = log.index_page(2, None, None).unwrap();
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].title, "First.");
        assert!(page.next.is_some());
        let rest = log.index_page(2, page.next.as_deref(), None).unwrap();
        assert_eq!(rest.items.len(), 1);
        assert_eq!(rest.items[0].title, "Third.");

        let read = log.read_page(None, 50).unwrap();
        assert!(read.items[0].starts_with("- 2026-12-05"));
        assert!(read.next.is_some(), "finished entry must name the next entry");
        let next = log.read_page(read.next.as_deref(), 50).unwrap();
        assert!(next.items[0].starts_with("- 2026-12-04"));
    }

    #[test]
    fn repo_log_page_splits_one_large_entry() {
        let dir = tmp_root();
        let path = dir.join("MEMORY.md");
        let big = format!("- 2026-12-05 — **Big.** {}\n", "x".repeat(100));
        fs::write(&path, big).unwrap();
        let log = MemoryLog::open(&path).unwrap();
        let first = log.read_page(None, 20).unwrap();
        let cursor = first.next.clone().expect("mid-entry next");
        assert!(cursor.contains('@'), "cursor continues inside the entry: {cursor}");
        let second = log.read_page(Some(&cursor), 200).unwrap();
        assert!(second.next.is_none());
    }

    #[test]
    fn repo_log_stale_cursor_is_named() {
        let dir = tmp_root();
        let path = dir.join("MEMORY.md");
        fs::write(&path, "- 2026-12-05 — **First.** Body.\n").unwrap();
        let log = MemoryLog::open(&path).unwrap();
        let err = log.index_page(2, Some("deadbeef"), None).unwrap_err();
        assert!(err.contains("stale cursor"), "named remedy: {err}");
    }

    #[test]
    fn repo_log_index_query_filters_before_paging() {
        let dir = tmp_root();
        let path = dir.join("MEMORY.md");
        fs::write(
            &path,
            "- 2026-12-05 — **MCP surface.** Body.\n\n- 2026-12-04 — **Other.** Body.\n\n- 2026-12-03 — **MCP paging.** Body.\n",
        )
        .unwrap();
        let log = MemoryLog::open(&path).unwrap();
        let page = log.index_page(10, None, Some("mcp")).unwrap();
        assert_eq!(page.items.len(), 2);
        assert!(page.items.iter().all(|e| e.title.contains("MCP")));
        assert_eq!(page.next, None);
    }

    #[test]
    fn store_list_page_query_filters_before_paging() {
        let root = tmp_root();
        let store = MemoryStore::open(&root, Path::new("/proj/query")).unwrap();
        for (slug, desc) in [("alpha", "mcp note"), ("beta", "other"), ("gamma", "mcp page")] {
            let entry = MemoryEntry {
                slug: slug.to_string(),
                description: desc.to_string(),
                body: format!("Body of {slug}.\n"),
                entry_type: EntryType::Fact,
                created: "2026-12-05".to_string(),
                last_edited: "2026-12-05".to_string(),
                superseded_by: String::new(),
            };
            store.write(&entry).unwrap();
        }
        let page = store.list_page(10, None, Some("MCP")).unwrap();
        assert_eq!(page.items.len(), 2);
        assert!(page.items.iter().all(|s| s.description.contains("mcp")));
    }

    #[test]
    fn an_exact_cap_page_is_whole_and_names_no_continuation() {
        let s = "a—b";
        let whole = slice_text(s, 0, s.len());
        assert_eq!(whole.text, s);
        assert_eq!(whole.next, None, "no empty page after an exact fit");

        let dir = tmp_root();
        let path = dir.join("MEMORY.md");
        let first = "- 2026-12-05 — **First.** One.\n";
        fs::write(&path, format!("{first}- 2026-12-04 — **Second.** Two.\n")).unwrap();
        let log = MemoryLog::open(&path).unwrap();
        let page = log.read_page(None, first.len()).unwrap();
        assert_eq!(page.items[0], first);
        let next = page.next.expect("the next entry is named");
        assert!(!next.contains('@'), "an exact fit does not cut the entry: {next}");
        assert!(log.read_page(Some(&next), 64).unwrap().items[0].contains("Second."));
    }

    #[test]
    fn an_empty_store_pages_to_nothing() {
        let dir = tmp_root();
        let log = MemoryLog::open(&dir.join("MEMORY.md")).unwrap();
        assert!(log.is_empty());
        let index = log.index_page(20, None, None).unwrap();
        assert!(index.items.is_empty());
        assert_eq!(index.next, None);
        let page = log.read_page(None, 8192).unwrap();
        assert!(page.items.is_empty());
        assert_eq!(page.next, None);
        assert_eq!(memory_index(&dir, "repo", 20, None, None).unwrap(), "(no repo memory entries)");

        let store = MemoryStore::open(&dir, Path::new("/proj/empty")).unwrap();
        let summaries = store.list_page(20, None, None).unwrap();
        assert!(summaries.items.is_empty());
        assert_eq!(summaries.next, None);
    }

    #[test]
    fn repo_index_prints_summaries_and_no_body() {
        let dir = tmp_root();
        fs::write(
            dir.join("MEMORY.md"),
            "- 2026-12-05 — **First.** The body text stays out.\n- 2026-12-04 — **Second.** So does this.\n",
        )
        .unwrap();
        let index = memory_index(&dir, "repo", 20, None, None).unwrap();
        assert!(index.contains("First.") && index.contains("Second."), "{index}");
        assert!(!index.contains("body text") && !index.contains("So does"), "{index}");
    }

    #[test]
    fn repo_log_headings_start_entries_and_date_the_bullets_under_them() {
        let log = "- 2026-12-05 — **Newest.** Body.\n# MEMORY.md\n\n### 2025-06-07 — Linter Implementation\n- Built the linter.\n#63 shipped as prose, not a heading.\n\n## plan/0036 done\n\nA paragraph.\n- 2026-07-26 — plan/0077 found a class.\n\n2026-06-30 — plan/0053 complete, as a paragraph.\n";
        let e = parse_log_entries(log);
        let got: Vec<(&str, &str)> = e.iter().map(|e| (e.date.as_str(), e.title.as_str())).collect();
        assert_eq!(
            got,
            [
                ("2026-12-05", "Newest."),
                ("", "MEMORY.md"),
                ("2025-06-07", "Linter Implementation"),
                ("2025-06-07", "Built the linter."),
                ("", "plan/0036 done"),
                ("2026-07-26", "plan/0077 found a class."),
                ("2026-06-30", "plan/0053 complete, as a paragraph."),
            ]
        );
        assert!(!log[e[0].start..e[0].end].contains("MEMORY.md"), "a heading never pads the bullet above it");
        assert!(log[e[3].start..e[3].end].contains("#63 shipped"), "an issue number is not a heading");
        assert!(log[e[4].start..e[4].end].contains("A paragraph."));
    }

    #[test]
    fn repo_cursor_survives_a_prepend_and_a_tail_append() {
        let dir = tmp_root();
        let path = dir.join("MEMORY.md");
        let body = "- 2026-12-05 — **First.** One.\n- 2026-12-04 — **Second.** Two.\n- 2026-12-03 — **Third.** Three.\n";
        fs::write(&path, body).unwrap();
        let page = MemoryLog::open(&path).unwrap().index_page(1, None, None).unwrap();
        let cursor = page.next.expect("more follow");
        fs::write(
            &path,
            format!("- 2026-12-06 — **Newest.** Zero.\n{body}- 2026-12-07 — **Appended.** Tail.\n"),
        )
        .unwrap();
        let rest = MemoryLog::open(&path).unwrap().index_page(10, Some(&cursor), None).unwrap();
        let titles: Vec<&str> = rest.items.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, ["Second.", "Third.", "Appended."]);
    }
}
