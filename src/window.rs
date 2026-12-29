//! プラグインの画面を載せるX11の窓。Wayland上でもXWayland経由で動く。

use crate::Result;
use crate::host::Plugin;
use clack_extensions::gui::{
    GuiApiType, GuiConfiguration, GuiSize, PluginGui, Window as ClapWindow,
};
use std::ffi::CString;
use std::os::fd::{AsRawFd, RawFd};
use std::sync::atomic::Ordering::Relaxed;
use x11rb::connection::Connection;
use x11rb::properties::WmSizeHints;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        WM_PROTOCOLS, WM_DELETE_WINDOW, _NET_WM_NAME, UTF8_STRING, _XEMBED, _XEMBED_INFO,
    }
}

pub struct PluginWindow {
    gui: PluginGui,
    /// プラグインが自前で窓を出すタイプの場合はNone。
    parent: Option<Parent>,
}

struct Parent {
    connection: RustConnection,
    window: Window,
    atoms: Atoms,
    resizable: bool,
    size: GuiSize,
    /// XEMBEDで埋め込まれた子の窓。
    embedded: Option<Window>,
    focused: bool,
}

/// XEMBEDの決まりで使う番号。
mod xembed {
    pub const EMBEDDED_NOTIFY: u32 = 0;
    pub const WINDOW_ACTIVATE: u32 = 1;
    pub const WINDOW_DEACTIVATE: u32 = 2;
    pub const REQUEST_FOCUS: u32 = 3;
    pub const FOCUS_IN: u32 = 4;
    pub const FOCUS_OUT: u32 = 5;
    /// `_XEMBED_INFO` のうち、子が表示を望んでいることを表すビット。
    pub const MAPPED: u32 = 1;
}

impl PluginWindow {
    /// 画面を開く。プラグインに画面が無ければNoneを返す。
    pub fn open(plugin: &mut Plugin, title: &str) -> Result<Option<Self>> {
        let handle = plugin.plugin_handle();
        let Some(gui) = handle.get_extension::<PluginGui>() else {
            return Ok(None);
        };
        let config = [false, true]
            .map(|is_floating| GuiConfiguration {
                api_type: GuiApiType::X11,
                is_floating,
            })
            .into_iter()
            .find(|c| gui.is_api_supported(&handle, *c));
        let Some(config) = config else {
            return Ok(None);
        };

        gui.create(&handle, config)?;
        let opened = (|| -> Result<Option<Parent>> {
            if config.is_floating {
                gui.suggest_title(&handle, &CString::new(title)?);
                gui.show(&handle)?;
                return Ok(None);
            }
            let resizable = gui.can_resize(&handle);
            let size = gui.get_size(&handle).unwrap_or(GuiSize {
                width: 640,
                height: 480,
            });
            let parent = Parent::new(title, size, resizable)?;
            // SAFETY: 窓は、プラグインの画面を破棄 (close) した後にだけ閉じる
            unsafe { gui.set_parent(&handle, ClapWindow::from_x11_handle(parent.window as _))? };
            // 埋め込みではshowが不要でエラーを返すプラグインもある
            let _ = gui.show(&handle);
            parent.connection.map_window(parent.window)?;
            parent.connection.flush()?;
            Ok(Some(parent))
        })();
        match opened {
            Ok(parent) => Ok(Some(Self { gui, parent })),
            Err(e) => {
                gui.destroy(&handle);
                Err(e)
            }
        }
    }

    pub fn fd(&self) -> Option<RawFd> {
        self.parent
            .as_ref()
            .map(|p| p.connection.stream().as_raw_fd())
    }

    /// 窓の出来事を処理する。閉じられたらfalse。
    pub fn update(&mut self, plugin: &mut Plugin) -> Result<bool> {
        let (closed, wanted) =
            plugin.access_shared_handler(|s| (s.gui_closed.swap(false, Relaxed), s.take_resize()));
        if closed {
            return Ok(false);
        }
        let Some(parent) = &mut self.parent else {
            return Ok(true);
        };

        if let Some(size) = wanted.filter(|s| *s != parent.size) {
            parent.set_size(size)?;
        }

        let mut dragged_to = None;
        while let Some(event) = parent.connection.poll_for_event()? {
            match event {
                Event::ClientMessage(e)
                    if e.type_ == parent.atoms.WM_PROTOCOLS
                        && e.data.as_data32()[0] == parent.atoms.WM_DELETE_WINDOW =>
                {
                    return Ok(false);
                }
                Event::ConfigureNotify(e) if e.window == parent.window => {
                    dragged_to = Some(GuiSize {
                        width: e.width as u32,
                        height: e.height as u32,
                    });
                }
                event => parent.handle_embedding(event)?,
            }
        }
        if let Some(size) = dragged_to.filter(|s| parent.resizable && *s != parent.size) {
            let handle = plugin.plugin_handle();
            let fitted = self.gui.adjust_size(&handle, size).unwrap_or(size);
            parent.size = size;
            if self.gui.set_size(&handle, fitted).is_ok() && fitted != size {
                parent.set_size(fitted)?;
            }
            parent.fit_embedded()?;
        }
        Ok(true)
    }

    pub fn close(self, plugin: &mut Plugin) {
        self.gui.destroy(&plugin.plugin_handle());
        if let Some(parent) = self.parent {
            let _ = parent.connection.destroy_window(parent.window);
            let _ = parent.connection.flush();
        }
    }
}

impl Parent {
    fn new(title: &str, size: GuiSize, resizable: bool) -> Result<Self> {
        let (connection, screen) =
            x11rb::connect(None).map_err(|e| format!("X11の画面に接続できません: {e}"))?;
        let screen = &connection.setup().roots[screen];
        let window = connection.generate_id()?;
        connection.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            screen.root,
            0,
            0,
            clamp(size.width),
            clamp(size.height),
            0,
            WindowClass::INPUT_OUTPUT,
            screen.root_visual,
            &CreateWindowAux::new()
                .background_pixel(screen.black_pixel)
                .event_mask(
                    EventMask::STRUCTURE_NOTIFY
                        | EventMask::SUBSTRUCTURE_NOTIFY
                        | EventMask::FOCUS_CHANGE
                        | EventMask::KEY_PRESS
                        | EventMask::KEY_RELEASE,
                ),
        )?;
        let atoms = Atoms::new(&connection)?.reply()?;
        connection.change_property32(
            PropMode::REPLACE,
            window,
            atoms.WM_PROTOCOLS,
            AtomEnum::ATOM,
            &[atoms.WM_DELETE_WINDOW],
        )?;
        connection.change_property8(
            PropMode::REPLACE,
            window,
            atoms._NET_WM_NAME,
            atoms.UTF8_STRING,
            title.as_bytes(),
        )?;
        let parent = Self {
            window,
            atoms,
            resizable,
            size,
            embedded: None,
            focused: false,
            connection,
        };
        parent.write_size_hints()?;
        Ok(parent)
    }

    /// 大きさを変えられないプラグインでは、窓の大きさも固定する。
    fn write_size_hints(&self) -> Result<()> {
        if !self.resizable {
            let size = Some((self.size.width as i32, self.size.height as i32));
            let hints = WmSizeHints {
                min_size: size,
                max_size: size,
                ..Default::default()
            };
            hints.set_normal_hints(&self.connection, self.window)?;
        }
        Ok(())
    }

    fn set_size(&mut self, size: GuiSize) -> Result<()> {
        self.size = size;
        self.write_size_hints()?;
        let (width, height) = (clamp(size.width) as u32, clamp(size.height) as u32);
        self.connection.configure_window(
            self.window,
            &ConfigureWindowAux::new().width(width).height(height),
        )?;
        self.fit_embedded()
    }

    /// GTKなどの画面は、XEMBEDの決まりに従って、載せる側が子の窓を表示し、大きさを合わせ、
    /// キー入力を渡す必要がある。自分で表示する普通の子の窓には何もしない。
    fn handle_embedding(&mut self, event: Event) -> Result<()> {
        match event {
            Event::CreateNotify(e) if e.parent == self.window => self.watch_child(e.window)?,
            Event::ReparentNotify(e) if e.parent == self.window => self.watch_child(e.window)?,
            Event::ReparentNotify(e) if self.embedded == Some(e.window) => self.embedded = None,
            Event::DestroyNotify(e) if self.embedded == Some(e.window) => self.embedded = None,
            Event::PropertyNotify(e) if e.atom == self.atoms._XEMBED_INFO => {
                self.embed(e.window)?;
            }
            Event::ClientMessage(e)
                if e.type_ == self.atoms._XEMBED
                    && e.data.as_data32()[1] == xembed::REQUEST_FOCUS
                    && self.focused =>
            {
                self.send_xembed(xembed::FOCUS_IN, 0)?;
            }
            Event::FocusIn(e) if is_real_focus_change(&e) => {
                self.focused = true;
                self.send_xembed(xembed::WINDOW_ACTIVATE, 0)?;
                self.send_xembed(xembed::FOCUS_IN, 0)?;
            }
            Event::FocusOut(e) if is_real_focus_change(&e) => {
                self.focused = false;
                self.send_xembed(xembed::FOCUS_OUT, 0)?;
                self.send_xembed(xembed::WINDOW_DEACTIVATE, 0)?;
            }
            Event::KeyPress(e) | Event::KeyRelease(e) if e.event == self.window => {
                if let Some(child) = self.embedded {
                    let forwarded = KeyPressEvent { event: child, ..e };
                    self.connection
                        .send_event(false, child, EventMask::NO_EVENT, forwarded)?;
                }
            }
            _ => {}
        }
        self.connection.flush()?;
        Ok(())
    }

    fn watch_child(&mut self, child: Window) -> Result<()> {
        // `_XEMBED_INFO` は後から付いたり変わったりするので、変化も見張る
        self.connection.change_window_attributes(
            child,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?;
        self.embed(child)
    }

    /// 子がXEMBEDに対応していれば載せ、望みどおりに表示するか隠す。
    fn embed(&mut self, child: Window) -> Result<()> {
        let info = self.atoms._XEMBED_INFO;
        let reply = self
            .connection
            .get_property(false, child, info, AtomEnum::ANY, 0, 2)?
            .reply();
        // 確かめる前に子が消えていることもある
        let Ok(reply) = reply else { return Ok(()) };
        let Some([version, flags]) = reply
            .value32()
            .and_then(|v| <[u32; 2]>::try_from(v.collect::<Vec<_>>()).ok())
        else {
            return Ok(());
        };
        if self.embedded != Some(child) {
            self.embedded = Some(child);
            self.fit_embedded()?;
            self.send_xembed(xembed::EMBEDDED_NOTIFY, version.min(1))?;
            if self.focused {
                self.send_xembed(xembed::WINDOW_ACTIVATE, 0)?;
                self.send_xembed(xembed::FOCUS_IN, 0)?;
            }
        }
        if flags & xembed::MAPPED != 0 {
            self.connection.map_window(child)?;
        } else {
            self.connection.unmap_window(child)?;
        }
        Ok(())
    }

    /// 子の窓を親と同じ大きさにする。
    fn fit_embedded(&self) -> Result<()> {
        if let Some(child) = self.embedded {
            let size = ConfigureWindowAux::new()
                .x(0)
                .y(0)
                .width(clamp(self.size.width) as u32)
                .height(clamp(self.size.height) as u32);
            self.connection.configure_window(child, &size)?;
        }
        self.connection.flush()?;
        Ok(())
    }

    fn send_xembed(&self, message: u32, version: u32) -> Result<()> {
        let Some(child) = self.embedded else {
            return Ok(());
        };
        let parent = if message == xembed::EMBEDDED_NOTIFY {
            self.window
        } else {
            0
        };
        let data = [x11rb::CURRENT_TIME, message, 0, parent, version];
        let event = ClientMessageEvent::new(32, child, self.atoms._XEMBED, data);
        self.connection
            .send_event(false, child, EventMask::NO_EVENT, event)?;
        Ok(())
    }
}

/// 子の窓との間の移動や、一時的なキー入力の横取りは数えない。
fn is_real_focus_change(e: &FocusInEvent) -> bool {
    matches!(e.mode, NotifyMode::NORMAL | NotifyMode::WHILE_GRABBED)
        && !matches!(
            e.detail,
            NotifyDetail::INFERIOR | NotifyDetail::POINTER | NotifyDetail::POINTER_ROOT
        )
}

fn clamp(length: u32) -> u16 {
    length.clamp(1, i16::MAX as u32) as u16
}
