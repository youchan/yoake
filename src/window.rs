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
    Atoms: AtomsCookie { WM_PROTOCOLS, WM_DELETE_WINDOW, _NET_WM_NAME, UTF8_STRING, }
}

pub struct PluginWindow {
    gui: PluginGui,
    /// プラグインが自前で窓を出すタイプの場合はNone。
    parent: Option<Parent>,
}

struct Parent {
    connection: RustConnection,
    window: Window,
    delete_window: Atom,
    resizable: bool,
    size: GuiSize,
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
                Event::ClientMessage(e) if e.data.as_data32()[0] == parent.delete_window => {
                    return Ok(false);
                }
                Event::ConfigureNotify(e) if e.window == parent.window => {
                    dragged_to = Some(GuiSize {
                        width: e.width as u32,
                        height: e.height as u32,
                    });
                }
                _ => {}
            }
        }
        if let Some(size) = dragged_to.filter(|s| parent.resizable && *s != parent.size) {
            let handle = plugin.plugin_handle();
            let fitted = self.gui.adjust_size(&handle, size).unwrap_or(size);
            parent.size = size;
            if self.gui.set_size(&handle, fitted).is_ok() && fitted != size {
                parent.set_size(fitted)?;
            }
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
                .event_mask(EventMask::STRUCTURE_NOTIFY),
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
            delete_window: atoms.WM_DELETE_WINDOW,
            resizable,
            size,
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
        self.connection.flush()?;
        Ok(())
    }
}

fn clamp(length: u32) -> u16 {
    length.clamp(1, i16::MAX as u32) as u16
}
