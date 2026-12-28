//! プラグインの設定 (音色や読み込んだファームウェアなど) の保存と復元。

use crate::Result;
use crate::discovery::{self, FoundPlugin};
use crate::host::Plugin;
use clack_extensions::state::PluginState;
use std::fs;
use std::path::{Path, PathBuf};

/// 設定を復元すると音が出なくなるプラグイン。指定が無ければ `--fresh` と同じ扱いにする。
///
/// - VIBE FM VST: 保存したミキサーの値を戻すと、PicoRuby VIBE FMのファームウェアが
///   クラッシュして無音になる。ファームウェアが直ったら、ここから外す。
const BROKEN_RESTORE: &[&str] = &["VIBE FM VST"];

/// 保存済みの設定の扱い。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// 指定なし。`BROKEN_RESTORE` のプラグイン以外は復元する。
    Auto,
    /// `--fresh`: 復元も自動保存もしない。
    Fresh,
    /// `--restore`: どのプラグインでも復元と自動保存をする。
    Restore,
}

impl Mode {
    /// 復元と自動保存をしないならtrue。
    fn is_fresh(self, name: &str, id: &str) -> bool {
        match self {
            Mode::Fresh => true,
            Mode::Restore => false,
            Mode::Auto => BROKEN_RESTORE
                .iter()
                .any(|broken| discovery::matches(name, id, broken)),
        }
    }
}

pub struct StateFile {
    path: PathBuf,
    /// falseのときは終了時の自動保存をしない。
    autosave: bool,
}

impl StateFile {
    /// 保存済みの設定があれば復元する。
    pub fn open(plugin: &mut Plugin, found: &FoundPlugin, mode: Mode) -> Result<Self> {
        let fresh = mode.is_fresh(&found.name, &found.id);
        if fresh && mode == Mode::Auto {
            println!(
                "注意: {} は設定を復元すると無音になることがあるため、復元も自動保存もしません \
                 (復元するには --restore)",
                found.name
            );
        }
        // 別々のプラグインが同じIDを名乗っていることがあるので、名前も含めて区別する
        let key: String = format!("{}-{}", found.name, found.id)
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || "._-".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let file_name = format!("{key}.clapstate");
        let data = data_home()?;
        let mut file = Self {
            path: data.join("yoake").join(&file_name),
            autosave: !fresh,
        };
        // 改名前 (jibun-daw) の設定しか無ければ、それを読む。保存先は新しい場所になる
        let old_path = data.join("jibun-daw").join(&file_name);
        let source = [&file.path, &old_path].into_iter().find(|p| p.exists());
        if let Some(source) = source.filter(|_| !fresh) {
            match load(plugin, source) {
                Ok(()) => println!("設定を復元しました: {}", source.display()),
                Err(e) => {
                    // 読めなかった設定を初期状態で上書きしてしまわないようにする
                    file.autosave = false;
                    eprintln!("注意: 保存済みの設定を復元できません ({e})。今回は自動保存しません");
                }
            }
        }
        Ok(file)
    }

    /// 保存する。1つ前の内容は `.bak` に残す。
    pub fn save(&self, plugin: &mut Plugin) -> Result<()> {
        let handle = plugin.plugin_handle();
        let ext = handle
            .get_extension::<PluginState>()
            .ok_or("プラグインが設定の保存に未対応")?;
        let mut data = Vec::new();
        ext.save(&handle, &mut data)?;

        fs::create_dir_all(self.path.parent().unwrap())?;
        let temporary = self.path.with_extension("tmp");
        fs::write(&temporary, data)?;
        if self.path.exists() {
            fs::rename(&self.path, self.path.with_extension("bak"))?;
        }
        fs::rename(&temporary, &self.path)?;
        println!("設定を保存しました: {}", self.path.display());
        Ok(())
    }

    pub fn save_on_exit(&self, plugin: &mut Plugin) {
        if self.autosave
            && let Err(e) = self.save(plugin)
        {
            eprintln!("注意: 設定を保存できません: {e}");
        }
    }
}

fn load(plugin: &mut Plugin, path: &Path) -> Result<()> {
    let data = fs::read(path)?;
    let handle = plugin.plugin_handle();
    let ext = handle
        .get_extension::<PluginState>()
        .ok_or("プラグインが設定の保存に未対応")?;
    Ok(ext.load(&handle, &mut data.as_slice())?)
}

fn data_home() -> Result<PathBuf> {
    Ok(
        match std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => PathBuf::from(std::env::var_os("HOME").ok_or("HOMEが設定されていません")?)
                .join(".local/share"),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_broken_plugins_start_fresh_by_default() {
        assert!(Mode::Auto.is_fresh("VIBE FM VST", "some.id"));
        assert!(!Mode::Auto.is_fresh("Nekobi", "studio.kx.distrho.nekobi"));
    }

    #[test]
    fn flags_win_over_the_default() {
        assert!(!Mode::Restore.is_fresh("VIBE FM VST", "some.id"));
        assert!(Mode::Fresh.is_fresh("Nekobi", "studio.kx.distrho.nekobi"));
    }
}
