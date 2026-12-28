//! CLAPプラグインを探して読み込む。

use crate::Result;
use clack_finder::{ClapFinder, PotentialClapFile};
use clack_host::entry::LibraryEntry;
use clack_host::prelude::*;
use std::ffi::CString;
use std::path::Path;

pub struct FoundPlugin {
    pub id: String,
    pub name: String,
    pub entry: PluginEntry,
}

/// 名前・ID・ファイルパスのどれかで、プラグインを1つ選ぶ。
pub fn find(query: &str) -> Result<FoundPlugin> {
    if query.ends_with(".clap") && Path::new(query).exists() {
        let files: Vec<_> = ClapFinder::new([query]).into_iter().collect();
        // ファイルを直接指定したときは、フォルダ形式でなければそのまま読み込む
        let found = if files.is_empty() {
            load(Path::new(query), Path::new(query))
        } else {
            files.iter().flat_map(load_file).collect()
        };
        return pick(found, query);
    }

    let mut files = installed_files();
    let needle = normalize(query);
    // 無関係なプラグインを読み込まなくて済むよう、ファイル名が合うものを先に試す
    let (likely, rest): (Vec<_>, Vec<_>) = files.drain(..).partition(|f| {
        f.bundle_path()
            .file_stem()
            .is_some_and(|s| normalize(&s.to_string_lossy()).contains(&needle))
    });
    for group in [likely, rest] {
        let found: Vec<_> = group
            .iter()
            .flat_map(load_file)
            .filter(|p| p.matches(query))
            .collect();
        if !found.is_empty() {
            return pick(found, query);
        }
    }
    Err(
        format!("「{query}」に合うCLAPプラグインがありません。`yoake list` で確認してください")
            .into(),
    )
}

pub fn print_list() {
    let mut plugins: Vec<_> = installed_files().iter().flat_map(load_file).collect();
    plugins.sort_by(|a, b| a.name.cmp(&b.name));
    for p in &plugins {
        println!("{}  [{}]", p.name, p.id);
    }
    if plugins.is_empty() {
        println!("CLAPプラグインが見つかりません。探した場所:");
        for path in clack_finder::standard_clap_paths() {
            println!("  {}", path.display());
        }
    }
}

fn pick(mut found: Vec<FoundPlugin>, query: &str) -> Result<FoundPlugin> {
    if let Some(i) = found.iter().position(|p| p.id == query || p.name == query) {
        return Ok(found.swap_remove(i));
    }
    // 同じプラグインが複数の場所に入っている場合は、最初の1つを使う
    let mut seen = std::collections::HashSet::new();
    found.retain(|p| seen.insert((p.id.clone(), p.name.clone())));
    match found.len() {
        0 => Err(format!("「{query}」からプラグインを読み込めません").into()),
        1 => Ok(found.remove(0)),
        _ => {
            let names: Vec<_> = found
                .iter()
                .map(|p| format!("  {}  [{}]", p.name, p.id))
                .collect();
            Err(format!(
                "候補が複数あります。名前かIDをそのまま指定してください:\n{}",
                names.join("\n")
            )
            .into())
        }
    }
}

impl FoundPlugin {
    /// 名前かIDに `needle` を含むか。
    pub fn matches(&self, needle: &str) -> bool {
        matches(&self.name, &self.id, needle)
    }
}

pub fn matches(name: &str, id: &str, needle: &str) -> bool {
    let needle = normalize(needle);
    normalize(name).contains(&needle) || normalize(id).contains(&needle)
}

/// "VIBE FM VST" と "vibefmvst" を同じものとして扱う。
fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn installed_files() -> Vec<PotentialClapFile> {
    ClapFinder::new(clack_finder::standard_clap_paths())
        .into_iter()
        .collect()
}

fn load_file(file: &PotentialClapFile) -> Vec<FoundPlugin> {
    load(file.executable_path(), file.bundle_path())
}

fn load(executable: &Path, bundle: &Path) -> Vec<FoundPlugin> {
    let try_load = || -> Result<PluginEntry> {
        let bundle = CString::new(bundle.to_string_lossy().into_owned())?;
        // SAFETY: 共有ライブラリの読み込みは中のコードを実行する。利用者がCLAPとして
        // インストールしたファイルだけを対象にしている。
        let library = unsafe { LibraryEntry::load_from_path(executable) }?;
        Ok(unsafe { PluginEntry::load_from(library, &bundle) }?)
    };
    let entry = match try_load() {
        Ok(entry) => entry,
        Err(e) => {
            eprintln!("注意: {} を読み込めません: {e}", bundle.display());
            return Vec::new();
        }
    };
    let Some(factory) = entry.get_plugin_factory() else {
        return Vec::new();
    };
    factory
        .plugin_descriptors()
        .filter_map(|d| {
            let id = d.id()?.to_str().ok()?.to_owned();
            let name = d
                .name()
                .map_or_else(|| id.clone(), |n| n.to_string_lossy().into_owned());
            Some(FoundPlugin {
                id,
                name,
                entry: entry.clone(),
            })
        })
        .collect()
}
