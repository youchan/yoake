//! プラグイン側から呼ばれるホスト機能。
//!
//! どのスレッドから呼ばれても安全なように、依頼はアトミック変数に記録するだけにして、
//! 実際の処理はメインループ (session.rs) が行う。

use crate::Result;
use crate::discovery::FoundPlugin;
use clack_extensions::audio_ports::{AudioPortRescanFlags, HostAudioPorts, HostAudioPortsImpl};
use clack_extensions::gui::{GuiSize, HostGui, HostGuiImpl};
use clack_extensions::latency::{HostLatency, HostLatencyImpl};
use clack_extensions::log::{HostLog, HostLogImpl, LogSeverity};
use clack_extensions::note_ports::{
    HostNotePorts, HostNotePortsImpl, NoteDialects, NotePortRescanFlags,
};
use clack_extensions::params::{
    HostParams, HostParamsImplMainThread, HostParamsImplShared, ParamClearFlags, ParamRescanFlags,
};
use clack_extensions::posix_fd::{FdFlags, HostPosixFd, HostPosixFdImpl, PluginPosixFd};
use clack_extensions::state::{HostState, HostStateImpl};
use clack_extensions::thread_check::{HostThreadCheck, HostThreadCheckImpl};
use clack_extensions::timer::{HostTimer, HostTimerImpl, PluginTimer, TimerId};
use clack_host::prelude::*;
use std::cell::{Cell, RefCell};
use std::ffi::CString;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

pub type Plugin = PluginInstance<DawHost>;

pub struct DawHost;

impl HostHandlers for DawHost {
    type Shared<'a> = Shared;
    type MainThread<'a> = MainThread;
    type AudioProcessor<'a> = ();

    fn declare_extensions(builder: &mut HostExtensions<Self>, _shared: &Self::Shared<'_>) {
        builder
            .register::<HostAudioPorts>()
            .register::<HostGui>()
            .register::<HostLatency>()
            .register::<HostLog>()
            .register::<HostNotePorts>()
            .register::<HostParams>()
            .register::<HostPosixFd>()
            .register::<HostState>()
            .register::<HostThreadCheck>()
            .register::<HostTimer>();
    }
}

pub fn instantiate(plugin: &FoundPlugin) -> Result<Plugin> {
    let info = HostInfo::new("Yoake", "Yoake", "", env!("CARGO_PKG_VERSION"))?;
    let id = CString::new(plugin.id.as_str())?;
    Ok(PluginInstance::new(
        |_| Shared::new(),
        |_| MainThread::default(),
        &plugin.entry,
        &id,
        &info,
    )?)
}

thread_local! {
    static IS_AUDIO_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// 音を作るスレッドの先頭で呼ぶ。
pub fn mark_audio_thread() {
    IS_AUDIO_THREAD.set(true);
}

/// 全スレッドから触れるデータ。
pub struct Shared {
    main_thread: ThreadId,
    pub callback_requested: AtomicBool,
    pub restart_requested: AtomicBool,
    pub gui_closed: AtomicBool,
    /// 上位32bitが幅、下位32bitが高さ。0は依頼なし。
    resize_requested: AtomicU64,
}

impl Shared {
    fn new() -> Self {
        Self {
            main_thread: std::thread::current().id(),
            callback_requested: AtomicBool::new(false),
            restart_requested: AtomicBool::new(false),
            gui_closed: AtomicBool::new(false),
            resize_requested: AtomicU64::new(0),
        }
    }

    pub fn take_resize(&self) -> Option<GuiSize> {
        match self.resize_requested.swap(0, Relaxed) {
            0 => None,
            v => Some(GuiSize {
                width: (v >> 32) as u32,
                height: v as u32,
            }),
        }
    }
}

impl SharedHandler<'_> for Shared {
    fn request_restart(&self) {
        self.restart_requested.store(true, Relaxed);
    }
    fn request_process(&self) {
        // 常に処理し続けているので、何もしなくてよい
    }
    fn request_callback(&self) {
        self.callback_requested.store(true, Relaxed);
    }
}

impl HostGuiImpl for Shared {
    fn resize_hints_changed(&self) {}
    fn request_resize(&self, size: GuiSize) -> std::result::Result<(), HostError> {
        self.resize_requested
            .store((size.width as u64) << 32 | size.height as u64, Relaxed);
        Ok(())
    }
    fn request_show(&self) -> std::result::Result<(), HostError> {
        Ok(())
    }
    fn request_hide(&self) -> std::result::Result<(), HostError> {
        Err(HostError::Message("画面を隠す操作には未対応"))
    }
    fn closed(&self, _was_destroyed: bool) {
        self.gui_closed.store(true, Relaxed);
    }
}

impl HostLogImpl for Shared {
    fn log(&self, severity: LogSeverity, message: &str) {
        if severity >= LogSeverity::Warning {
            eprintln!("[プラグイン {severity}] {message}");
        }
    }
}

impl HostParamsImplShared for Shared {
    fn request_flush(&self) {
        // 常に処理し続けているので、値の変更は次のprocessで届く
    }
}

impl HostThreadCheckImpl for Shared {
    fn is_main_thread(&self) -> bool {
        std::thread::current().id() == self.main_thread
    }
    fn is_audio_thread(&self) -> bool {
        IS_AUDIO_THREAD.get()
    }
}

struct Timer {
    id: TimerId,
    period: Duration,
    next: Instant,
}

/// メインスレッドだけが触るデータ。
#[derive(Default)]
pub struct MainThread {
    timers: RefCell<Vec<Timer>>,
    last_timer_id: Cell<u32>,
    fds: RefCell<Vec<(RawFd, FdFlags)>>,
}

impl MainThreadHandler<'_> for MainThread {}

impl HostTimerImpl for MainThread {
    fn register_timer(&self, period_ms: u32) -> std::result::Result<TimerId, HostError> {
        let id = TimerId(self.last_timer_id.get() + 1);
        self.last_timer_id.set(id.0);
        let period = Duration::from_millis(period_ms.max(5) as u64);
        self.timers.borrow_mut().push(Timer {
            id,
            period,
            next: Instant::now() + period,
        });
        Ok(id)
    }
    fn unregister_timer(&self, id: TimerId) -> std::result::Result<(), HostError> {
        let mut timers = self.timers.borrow_mut();
        let before = timers.len();
        timers.retain(|t| t.id != id);
        if timers.len() < before {
            Ok(())
        } else {
            Err(HostError::Message("登録されていないタイマー"))
        }
    }
}

impl HostPosixFdImpl for MainThread {
    fn register_fd(&self, fd: RawFd, flags: FdFlags) -> std::result::Result<(), HostError> {
        let mut fds = self.fds.borrow_mut();
        if fds.iter().any(|f| f.0 == fd) {
            return Err(HostError::Message("登録済みのファイルディスクリプタ"));
        }
        fds.push((fd, flags));
        Ok(())
    }
    fn modify_fd(&self, fd: RawFd, flags: FdFlags) -> std::result::Result<(), HostError> {
        let mut fds = self.fds.borrow_mut();
        let entry = fds.iter_mut().find(|f| f.0 == fd);
        entry
            .ok_or(HostError::Message("登録されていないファイルディスクリプタ"))?
            .1 = flags;
        Ok(())
    }
    fn unregister_fd(&self, fd: RawFd) -> std::result::Result<(), HostError> {
        self.fds.borrow_mut().retain(|f| f.0 != fd);
        Ok(())
    }
}

impl HostAudioPortsImpl for MainThread {
    fn is_rescan_flag_supported(&self, _flag: AudioPortRescanFlags) -> bool {
        false
    }
    fn rescan(&self, _flags: AudioPortRescanFlags) {}
}

impl HostNotePortsImpl for MainThread {
    fn supported_dialects(&self) -> NoteDialects {
        NoteDialects::CLAP | NoteDialects::MIDI
    }
    fn rescan(&self, _flags: NotePortRescanFlags) {}
}

impl HostParamsImplMainThread for MainThread {
    fn rescan(&self, _flags: ParamRescanFlags) {}
    fn clear(&self, _param_id: ClapId, _flags: ParamClearFlags) {}
}

impl HostStateImpl for MainThread {
    fn mark_dirty(&self) {
        // 終了時に必ず保存するので、記録は不要
    }
}

impl HostLatencyImpl for MainThread {
    fn changed(&self) {}
}

/// 溜まっている依頼を片付け、イベントかタイマーが来るまで最大 `max_wait` だけ待つ。
///
/// `extra_fds` はホスト自身の窓の接続と、画面のスレッドからの合図。プラグインの画面は、ここでのタイマーと
/// ファイルディスクリプタの通知を使って動く。
pub fn pump(plugin: &mut Plugin, extra_fds: &[RawFd], max_wait: Duration) {
    if plugin.access_shared_handler(|s| s.callback_requested.swap(false, Relaxed)) {
        plugin.call_on_main_thread_callback();
    }

    let now = Instant::now();
    // コールバック中にタイマーやfdが増減しても困らないよう、一覧をコピーしてから呼ぶ
    let (due, next, fds) = plugin.access_handler(|h| {
        let mut due = Vec::new();
        let mut timers = h.timers.borrow_mut();
        for t in timers.iter_mut().filter(|t| t.next <= now) {
            due.push(t.id);
            t.next = now + t.period;
        }
        (
            due,
            timers.iter().map(|t| t.next).min(),
            h.fds.borrow().clone(),
        )
    });

    if let Some(ext) = plugin.plugin_handle().get_extension::<PluginTimer>() {
        for id in due {
            // 先に呼んだタイマーの処理で解除されていたら呼ばない
            if plugin.access_handler(|h| h.timers.borrow().iter().any(|t| t.id == id)) {
                ext.on_timer(&plugin.plugin_handle(), id);
            }
        }
    }

    let wait = next.map_or(max_wait, |n| {
        n.saturating_duration_since(Instant::now()).min(max_wait)
    });
    let mut polls: Vec<libc::pollfd> = fds
        .iter()
        .map(|&(fd, flags)| {
            let mut events = 0;
            if flags.contains(FdFlags::READ) {
                events |= libc::POLLIN;
            }
            if flags.contains(FdFlags::WRITE) {
                events |= libc::POLLOUT;
            }
            libc::pollfd {
                fd,
                events,
                revents: 0,
            }
        })
        .chain(extra_fds.iter().map(|&fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        }))
        .collect();
    // SAFETY: ポインタと長さは生きているVecのもの
    let ready = unsafe {
        libc::poll(
            polls.as_mut_ptr(),
            polls.len() as _,
            wait.as_millis() as i32,
        )
    };
    if ready <= 0 {
        return;
    }

    let Some(ext) = plugin.plugin_handle().get_extension::<PluginPosixFd>() else {
        return;
    };
    for p in &polls[..fds.len()] {
        let mut flags = FdFlags::empty();
        flags.set(FdFlags::READ, p.revents & libc::POLLIN != 0);
        flags.set(FdFlags::WRITE, p.revents & libc::POLLOUT != 0);
        flags.set(
            FdFlags::ERROR,
            p.revents & (libc::POLLERR | libc::POLLHUP) != 0,
        );
        let still_registered =
            plugin.access_handler(|h| h.fds.borrow().iter().any(|f| f.0 == p.fd));
        if !flags.is_empty() && still_registered {
            ext.on_fd(&plugin.plugin_handle(), p.fd, flags);
        }
    }
}
