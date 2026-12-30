// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Read tools: they look and answer at once, and change nothing.
//!
//! Content is read only by `files_read_text` and `files_duplicates`, and
//! only for files whose content is on this PC: OneDrive files that are
//! online only are skipped with a reason, so nothing is downloaded.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Attrs, WalkCounts, WalkEntry, count, key, meta, modified_ms, name_of, online_only, parse, spec,
    walk,
};
use crate::error::ToolError;
use crate::tool::{Tier, Tool, ToolCtx, ToolOutcome, ToolResult, ToolSpec};

/// The Read tools of this module.
pub(super) fn tools(attrs: &Attrs) -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(ListTool::new(attrs.clone())),
        Arc::new(SearchTool::new(attrs.clone())),
        Arc::new(StatTool::new(attrs.clone())),
        Arc::new(ReadTextTool::new(attrs.clone())),
        Arc::new(LargestTool::new(attrs.clone())),
        Arc::new(DuplicatesTool::new(attrs.clone())),
    ]
}

fn done(summary: String, data: Value) -> Result<ToolOutcome, ToolError> {
    Ok(ToolOutcome::Done(ToolResult { summary, data }))
}

/// A folder argument: checked for reading, must exist as a folder.
fn folder(ctx: &ToolCtx, path: &Path) -> Result<PathBuf, ToolError> {
    let path = ctx.check_read(path)?;
    match meta(&path)? {
        Some(meta) if meta.is_dir() => Ok(path),
        Some(_) => Err(ToolError::InvalidArgs(format!(
            "{} is a file, not a folder.",
            path.display()
        ))),
        None => Err(ToolError::NotFound(path.display().to_string())),
    }
}

fn kind(is_dir: bool) -> &'static str {
    if is_dir { "folder" } else { "file" }
}

fn entry_json(attrs: &Attrs, entry: &WalkEntry) -> Value {
    json!({
        "path": entry.path,
        "name": name_of(&entry.path),
        "kind": kind(entry.is_dir),
        "size": entry.size,
        "modifiedMs": entry.modified_ms,
        "isOnlineOnly": !entry.is_dir && online_only(attrs, &entry.path),
    })
}

fn skipped_json(counts: &WalkCounts) -> Value {
    json!({
        "denied": counts.denied,
        "unreadable": counts.unreadable,
        "truncated": counts.truncated,
        "depthLimited": counts.depth_limited,
    })
}

// ---------------------------------------------------------------- files_list

/// `files_list`: the entries of one folder, paged.
pub struct ListTool {
    spec: ToolSpec,
    attrs: Attrs,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListArgs {
    path: PathBuf,
    #[serde(default)]
    offset: usize,
    limit: Option<usize>,
}

impl ListTool {
    /// Default page size.
    pub const DEFAULT_LIMIT: usize = 200;
    /// Largest page size.
    pub const MAX_LIMIT: usize = 1000;

    pub(super) fn new(attrs: Attrs) -> Self {
        let spec = spec(
            "files_list",
            "List a folder",
            "Entries of a folder: name, kind, size, modified time and whether the file is \
             online only (OneDrive). Sorted by name, paged with offset and limit (default 200, \
             max 1000). Entries agents may not see are left out and counted.",
            Tier::Read,
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Folder to list" },
                    "offset": { "type": "integer", "minimum": 0 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": Self::MAX_LIMIT }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        );
        Self { spec, attrs }
    }
}

impl Tool for ListTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: Value) -> Result<ToolOutcome, ToolError> {
        let args: ListArgs = parse(args)?;
        let limit = args.limit.unwrap_or(Self::DEFAULT_LIMIT);
        if limit == 0 || limit > Self::MAX_LIMIT {
            return Err(ToolError::InvalidArgs(format!(
                "limit must be between 1 and {}.",
                Self::MAX_LIMIT
            )));
        }
        let dir = folder(ctx, &args.path)?;
        let mut entries = Vec::new();
        let counts = walk(ctx, &dir, 1, &|_| true, &mut |entry| {
            entries.push((key(&entry.path), entry_json(&self.attrs, entry)));
            Ok(true)
        })?;
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let total = entries.len();
        let page: Vec<Value> = entries
            .into_iter()
            .skip(args.offset)
            .take(limit)
            .map(|(_, value)| value)
            .collect();
        let shown = page.len();
        done(
            format!(
                "{} in {} (showing {} from {}).",
                count(total, "entry", "entries"),
                dir.display(),
                shown,
                args.offset
            ),
            json!({
                "path": dir,
                "total": total,
                "offset": args.offset,
                "entries": page,
                "skipped": skipped_json(&counts),
            }),
        )
    }
}

// -------------------------------------------------------------- files_search

/// `files_search`: names matching a glob or a substring under a folder.
pub struct SearchTool {
    spec: ToolSpec,
    attrs: Attrs,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SearchArgs {
    path: PathBuf,
    pattern: String,
    max_results: Option<usize>,
    max_depth: Option<usize>,
}

impl SearchTool {
    /// Default and largest number of results.
    pub const DEFAULT_RESULTS: usize = 100;
    /// Largest number of results.
    pub const MAX_RESULTS: usize = 500;
    /// Default folder depth.
    pub const DEFAULT_DEPTH: usize = 8;
    /// Largest folder depth.
    pub const MAX_DEPTH: usize = 32;

    pub(super) fn new(attrs: Attrs) -> Self {
        let spec = spec(
            "files_search",
            "Search file names",
            "Files and folders under a folder whose name matches a pattern: a glob with * and ? \
             (e.g. *.pdf), or otherwise a part of the name. Case-insensitive. Up to 500 results \
             and 32 folder levels.",
            Tier::Read,
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "pattern": { "type": "string", "minLength": 1 },
                    "maxResults": { "type": "integer", "minimum": 1, "maximum": Self::MAX_RESULTS },
                    "maxDepth": { "type": "integer", "minimum": 1, "maximum": Self::MAX_DEPTH }
                },
                "required": ["path", "pattern"],
                "additionalProperties": false
            }),
        );
        Self { spec, attrs }
    }
}

/// Case-insensitive glob match with `*` and `?`.
fn glob_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pi, mut ni) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ni));
            pi += 1;
        } else if let Some((sp, sn)) = star {
            pi = sp + 1;
            ni = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

fn name_matches(pattern: &str, name: &str) -> bool {
    if pattern.contains(['*', '?']) {
        glob_match(pattern, name)
    } else {
        name.to_lowercase().contains(&pattern.to_lowercase())
    }
}

impl Tool for SearchTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: Value) -> Result<ToolOutcome, ToolError> {
        let args: SearchArgs = parse(args)?;
        if args.pattern.trim().is_empty() {
            return Err(ToolError::InvalidArgs("pattern may not be empty.".into()));
        }
        let max_results = args.max_results.unwrap_or(Self::DEFAULT_RESULTS);
        let max_depth = args.max_depth.unwrap_or(Self::DEFAULT_DEPTH);
        if max_results == 0 || max_results > Self::MAX_RESULTS {
            return Err(ToolError::InvalidArgs(format!(
                "maxResults must be between 1 and {}.",
                Self::MAX_RESULTS
            )));
        }
        if max_depth == 0 || max_depth > Self::MAX_DEPTH {
            return Err(ToolError::InvalidArgs(format!(
                "maxDepth must be between 1 and {}.",
                Self::MAX_DEPTH
            )));
        }
        let dir = folder(ctx, &args.path)?;
        let mut results = Vec::new();
        let mut more = false;
        let counts = walk(ctx, &dir, max_depth, &|_| false, &mut |entry| {
            if name_matches(&args.pattern, &name_of(&entry.path)) {
                if results.len() == max_results {
                    more = true;
                    return Ok(false);
                }
                results.push(entry_json(&self.attrs, entry));
            }
            Ok(true)
        })?;
        done(
            format!(
                "{} matching \"{}\" under {}{}.",
                count(results.len(), "entry", "entries"),
                args.pattern,
                dir.display(),
                if more { " (more not shown)" } else { "" }
            ),
            json!({
                "path": dir,
                "pattern": args.pattern,
                "results": results,
                "more": more,
                "skipped": skipped_json(&counts),
            }),
        )
    }
}

// ---------------------------------------------------------------- files_stat

/// `files_stat`: details of one path.
pub struct StatTool {
    spec: ToolSpec,
    attrs: Attrs,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PathArgs {
    path: PathBuf,
}

impl StatTool {
    pub(super) fn new(attrs: Attrs) -> Self {
        let spec = spec(
            "files_stat",
            "Details of a path",
            "Whether a path exists, its kind, size, created and modified times, read-only and \
             hidden flags, and whether it is a OneDrive file that is online only.",
            Tier::Read,
            json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"],
                "additionalProperties": false
            }),
        );
        Self { spec, attrs }
    }
}

impl Tool for StatTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: Value) -> Result<ToolOutcome, ToolError> {
        let args: PathArgs = parse(args)?;
        let path = ctx.check_read(&args.path)?;
        let Some(meta) = meta(&path)? else {
            return done(
                format!("{} does not exist.", path.display()),
                json!({ "path": path, "exists": false }),
            );
        };
        let info = self.attrs.info(&path).ok().flatten();
        let attributes = info.map(|i| i.attributes).unwrap_or(0);
        let created_ms = meta
            .created()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|d| i64::try_from(d.as_millis()).ok());
        let is_dir = meta.is_dir();
        done(
            format!(
                "{} is a {} of {} bytes.",
                path.display(),
                kind(is_dir),
                if is_dir { 0 } else { meta.len() }
            ),
            json!({
                "path": path,
                "exists": true,
                "kind": kind(is_dir),
                "size": if is_dir { 0 } else { meta.len() },
                "createdMs": created_ms,
                "modifiedMs": modified_ms(&meta),
                "readOnly": meta.permissions().readonly(),
                "hidden": attributes & 0x2 != 0,
                "isCloudFile": info.is_some_and(|i| i.is_cloud()),
                "isOnlineOnly": !is_dir && online_only(&self.attrs, &path),
            }),
        )
    }
}

// ----------------------------------------------------------- files_read_text

/// `files_read_text`: the start of a text file.
pub struct ReadTextTool {
    spec: ToolSpec,
    attrs: Attrs,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReadTextArgs {
    path: PathBuf,
    max_kb: Option<usize>,
}

/// Extensions that are never text.
const BINARY_EXTENSIONS: &[&str] = &[
    "exe", "dll", "sys", "msi", "msix", "appx", "bin", "dat", "iso", "img", "vhd", "vhdx", "zip",
    "7z", "rar", "gz", "bz2", "xz", "zst", "tar", "cab", "jar", "apk", "png", "jpg", "jpeg", "gif",
    "bmp", "webp", "heic", "ico", "tif", "tiff", "psd", "pdf", "doc", "docx", "xls", "xlsx", "ppt",
    "pptx", "odt", "mp3", "mp4", "mkv", "mov", "avi", "wav", "flac", "ogg", "m4a", "wmv", "webm",
    "db", "sqlite", "sqlite3", "class", "pyc", "o", "obj", "lib", "a", "so", "dylib", "pdb",
    "rlib", "woff", "woff2", "ttf", "otf", "eot",
];

impl ReadTextTool {
    /// Default amount read, in KB.
    pub const DEFAULT_KB: usize = 64;
    /// Largest amount read, in KB.
    pub const MAX_KB: usize = 256;

    pub(super) fn new(attrs: Attrs) -> Self {
        let spec = spec(
            "files_read_text",
            "Read a text file",
            "The first KB of a text file (default 64, max 256), as text. UTF-8 and UTF-16 \
             (with a byte order mark) are recognised. Binary files and OneDrive files that are \
             online only are refused; nothing is downloaded.",
            Tier::Read,
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "maxKb": { "type": "integer", "minimum": 1, "maximum": Self::MAX_KB }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        );
        Self { spec, attrs }
    }
}

/// Decodes the start of a file: (encoding, text), or `None` if binary.
fn decode(bytes: &[u8]) -> Option<(&'static str, String)> {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        if rest.contains(&0) {
            return None;
        }
        return Some(("utf-8", String::from_utf8_lossy(rest).to_string()));
    }
    let utf16 = |rest: &[u8], le: bool| -> String {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                if le {
                    u16::from_le_bytes(*pair)
                } else {
                    u16::from_be_bytes(*pair)
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    };
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return Some(("utf-16le", utf16(rest, true)));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return Some(("utf-16be", utf16(rest, false)));
    }
    if bytes.contains(&0) {
        return None;
    }
    Some(("utf-8", String::from_utf8_lossy(bytes).to_string()))
}

impl Tool for ReadTextTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: Value) -> Result<ToolOutcome, ToolError> {
        let args: ReadTextArgs = parse(args)?;
        let max_kb = args.max_kb.unwrap_or(Self::DEFAULT_KB);
        if max_kb == 0 || max_kb > Self::MAX_KB {
            return Err(ToolError::InvalidArgs(format!(
                "maxKb must be between 1 and {}.",
                Self::MAX_KB
            )));
        }
        let path = ctx.check_read(&args.path)?;
        let size = match meta(&path)? {
            Some(meta) if meta.is_file() => meta.len(),
            Some(_) => {
                return Err(ToolError::InvalidArgs(format!(
                    "{} is not a file.",
                    path.display()
                )));
            }
            None => return Err(ToolError::NotFound(path.display().to_string())),
        };
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if BINARY_EXTENSIONS.contains(&ext.as_str()) {
            return Err(ToolError::Failed(format!(
                "{} is a binary file (.{ext}), so it is not read as text.",
                path.display()
            )));
        }
        if online_only(&self.attrs, &path) {
            return Err(ToolError::Failed(format!(
                "{} is stored online only (OneDrive); its content is not on this PC, and agents \
                 never download files.",
                path.display()
            )));
        }
        let limit = max_kb * 1024;
        let mut buffer = Vec::with_capacity(limit.min(usize::try_from(size).unwrap_or(limit)));
        std::fs::File::open(&path)
            .and_then(|file| file.take(limit as u64).read_to_end(&mut buffer))
            .map_err(|err| ToolError::io(&path, &err))?;
        let Some((encoding, text)) = decode(&buffer) else {
            return Err(ToolError::Failed(format!(
                "{} looks like a binary file, so it is not read as text.",
                path.display()
            )));
        };
        let truncated = (buffer.len() as u64) < size;
        done(
            format!(
                "Read {} of {} bytes of {} ({encoding}){}.",
                buffer.len(),
                size,
                path.display(),
                if truncated {
                    ", the rest was not read"
                } else {
                    ""
                }
            ),
            json!({
                "path": path,
                "encoding": encoding,
                "size": size,
                "bytesRead": buffer.len(),
                "truncated": truncated,
                "text": text,
            }),
        )
    }
}

// ------------------------------------------------------------- files_largest

/// `files_largest`: the biggest files and totals per category.
pub struct LargestTool {
    spec: ToolSpec,
    attrs: Attrs,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LargestArgs {
    path: PathBuf,
    top: Option<usize>,
}

impl LargestTool {
    /// Default number of files.
    pub const DEFAULT_TOP: usize = 20;
    /// Largest number of files.
    pub const MAX_TOP: usize = 200;

    pub(super) fn new(attrs: Attrs) -> Self {
        let spec = spec(
            "files_largest",
            "Largest files",
            "The biggest files under a folder (default 20, max 200) and the total size per \
             category (videos, images, documents...). Sizes only; no content is read.",
            Tier::Read,
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "top": { "type": "integer", "minimum": 1, "maximum": Self::MAX_TOP }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        );
        Self { spec, attrs }
    }
}

fn category_of(path: &Path) -> core_files::analyze::FileCategory {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    core_files::analyze::FileCategory::for_extension(&ext)
}

impl Tool for LargestTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: Value) -> Result<ToolOutcome, ToolError> {
        let args: LargestArgs = parse(args)?;
        let top = args.top.unwrap_or(Self::DEFAULT_TOP);
        if top == 0 || top > Self::MAX_TOP {
            return Err(ToolError::InvalidArgs(format!(
                "top must be between 1 and {}.",
                Self::MAX_TOP
            )));
        }
        let dir = folder(ctx, &args.path)?;
        let mut files: Vec<(u64, PathBuf, Option<i64>)> = Vec::new();
        let mut categories: HashMap<core_files::analyze::FileCategory, (u64, u64)> = HashMap::new();
        let (mut total_bytes, mut total_files) = (0u64, 0u64);
        let counts = walk(ctx, &dir, usize::MAX, &|_| false, &mut |entry| {
            if !entry.is_dir {
                total_bytes += entry.size;
                total_files += 1;
                let slot = categories.entry(category_of(&entry.path)).or_default();
                slot.0 += entry.size;
                slot.1 += 1;
                files.push((entry.size, entry.path.clone(), entry.modified_ms));
                if files.len() > top * 4 {
                    files.sort_by_key(|f| std::cmp::Reverse(f.0));
                    files.truncate(top);
                }
            }
            Ok(true)
        })?;
        files.sort_by_key(|f| std::cmp::Reverse(f.0));
        files.truncate(top);
        let mut categories: Vec<_> = categories.into_iter().collect();
        categories.sort_by_key(|c| std::cmp::Reverse(c.1.0));
        let largest: Vec<Value> = files
            .iter()
            .map(|(size, path, modified)| {
                json!({
                    "path": path,
                    "name": name_of(path),
                    "size": size,
                    "modifiedMs": modified,
                    "category": category_of(path),
                    "isOnlineOnly": online_only(&self.attrs, path),
                })
            })
            .collect();
        done(
            format!(
                "{} under {} take {} bytes; the largest is {}.",
                count(
                    usize::try_from(total_files).unwrap_or(usize::MAX),
                    "file",
                    "files"
                ),
                dir.display(),
                total_bytes,
                files
                    .first()
                    .map(|(size, path, _)| format!("{} ({size} bytes)", name_of(path)))
                    .unwrap_or_else(|| "none".into())
            ),
            json!({
                "path": dir,
                "totalBytes": total_bytes,
                "totalFiles": total_files,
                "largest": largest,
                "categories": categories
                    .into_iter()
                    .map(|(category, (bytes, files))| json!({ "category": category, "bytes": bytes, "files": files }))
                    .collect::<Vec<_>>(),
                "skipped": skipped_json(&counts),
            }),
        )
    }
}

// ---------------------------------------------------------- files_duplicates

/// `files_duplicates`: groups of byte-identical files (BLAKE3).
pub struct DuplicatesTool {
    spec: ToolSpec,
    attrs: Attrs,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DuplicatesArgs {
    path: PathBuf,
    min_size: Option<u64>,
}

impl DuplicatesTool {
    /// Default smallest file size compared, in bytes.
    pub const DEFAULT_MIN_SIZE: u64 = 1024;
    /// Most groups returned.
    pub const MAX_GROUPS: usize = 200;

    pub(super) fn new(attrs: Attrs) -> Self {
        let spec = spec(
            "files_duplicates",
            "Find duplicate files",
            "Groups of byte-identical files under a folder (BLAKE3 of the content), largest \
             waste first. Files smaller than minSize (default 1024 bytes) are ignored. OneDrive \
             files that are online only are skipped and counted; nothing is downloaded.",
            Tier::Read,
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "minSize": { "type": "integer", "minimum": 1 }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        );
        Self { spec, attrs }
    }
}

fn hash_file(ctx: &ToolCtx, path: &Path) -> Result<Option<String>, ToolError> {
    let Ok(mut file) = std::fs::File::open(path) else {
        return Ok(None);
    };
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; 128 * 1024];
    loop {
        ctx.check_cancelled()?;
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buffer[..n]);
            }
            Err(_) => return Ok(None),
        }
    }
    Ok(Some(hasher.finalize().to_hex().to_string()))
}

impl Tool for DuplicatesTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: Value) -> Result<ToolOutcome, ToolError> {
        let args: DuplicatesArgs = parse(args)?;
        let min_size = args.min_size.unwrap_or(Self::DEFAULT_MIN_SIZE).max(1);
        let dir = folder(ctx, &args.path)?;
        let mut by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
        let mut online = 0u64;
        let mut scanned = 0u64;
        let counts = walk(ctx, &dir, usize::MAX, &|_| false, &mut |entry| {
            if !entry.is_dir && entry.size >= min_size {
                if online_only(&self.attrs, &entry.path) {
                    online += 1;
                } else {
                    scanned += 1;
                    by_size
                        .entry(entry.size)
                        .or_default()
                        .push(entry.path.clone());
                }
            }
            Ok(true)
        })?;
        let mut groups = Vec::new();
        let mut unreadable = 0u64;
        for (size, paths) in by_size.into_iter().filter(|(_, paths)| paths.len() > 1) {
            let mut by_hash: HashMap<String, Vec<PathBuf>> = HashMap::new();
            for path in paths {
                match hash_file(ctx, &path)? {
                    Some(hash) => by_hash.entry(hash).or_default().push(path),
                    None => unreadable += 1,
                }
            }
            for (hash, mut files) in by_hash.into_iter().filter(|(_, files)| files.len() > 1) {
                files.sort_by_key(|path| key(path));
                let wasted = size * (files.len() as u64 - 1);
                groups.push((wasted, size, hash, files));
            }
        }
        groups.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(&b.2)));
        let total_groups = groups.len();
        let wasted: u64 = groups.iter().map(|g| g.0).sum();
        groups.truncate(Self::MAX_GROUPS);
        done(
            format!(
                "{} of identical files under {}, {} bytes could be freed{}.",
                count(total_groups, "group", "groups"),
                dir.display(),
                wasted,
                if online > 0 {
                    format!(
                        "; {} online only (OneDrive) not compared",
                        count(
                            usize::try_from(online).unwrap_or(usize::MAX),
                            "file",
                            "files"
                        )
                    )
                } else {
                    String::new()
                }
            ),
            json!({
                "path": dir,
                "groups": groups
                    .into_iter()
                    .map(|(wasted, size, hash, files)| json!({
                        "hash": hash,
                        "sizeBytes": size,
                        "wastedBytes": wasted,
                        "files": files,
                    }))
                    .collect::<Vec<_>>(),
                "totalGroups": total_groups,
                "wastedBytes": wasted,
                "filesCompared": scanned,
                "skippedOnlineOnly": online,
                "unreadable": unreadable,
                "skipped": skipped_json(&counts),
            }),
        )
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn globs() {
        assert!(glob_match("*.pdf", "Report.PDF"));
        assert!(glob_match("a?c", "abc"));
        assert!(glob_match("*", ""));
        assert!(glob_match("*a*b*", "xxaYYb"));
        assert!(!glob_match("*.pdf", "report.pdfx"));
        assert!(!glob_match("a?c", "ac"));
        assert!(name_matches("port", "Report.pdf"));
        assert!(!name_matches("x", "Report.pdf"));
    }

    #[test]
    fn decoding() {
        assert_eq!(decode(b"hi").unwrap(), ("utf-8", "hi".into()));
        assert_eq!(
            decode(&[0xEF, 0xBB, 0xBF, b'h']).unwrap(),
            ("utf-8", "h".into())
        );
        assert_eq!(
            decode(&[0xFF, 0xFE, b'h', 0]).unwrap(),
            ("utf-16le", "h".into())
        );
        assert_eq!(
            decode(&[0xFE, 0xFF, 0, b'h']).unwrap(),
            ("utf-16be", "h".into())
        );
        assert!(decode(b"a\0b").is_none());
    }
}
