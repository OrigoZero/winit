//! Handling of `zwp_tablet_v2`: pens, erasers and the other tablet tools.
//!
//! A compositor stops emulating the pointer for a tool once a client binds the tablet seat, so the
//! tools drive the mouse events of the window from here: each frame of a tool becomes a
//! `WindowEvent::TabletTool`, followed by the `CursorEntered` / `CursorMoved` / `MouseInput` /
//! `CursorLeft` events of the same sample.

use std::sync::Mutex;

use sctk::compositor::SurfaceData;
use sctk::globals::GlobalData;
use sctk::reexports::client::globals::{BindError, GlobalList};
use sctk::reexports::client::protocol::wl_seat::WlSeat;
use sctk::reexports::client::protocol::wl_surface::WlSurface;
use sctk::reexports::client::{
    delegate_dispatch, event_created_child, Connection, Dispatch, Proxy, QueueHandle, WEnum,
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
    Shape, WpCursorShapeDeviceV1,
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_manager_v2::ZwpTabletManagerV2;
use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_pad_group_v2::{
    self, ZwpTabletPadGroupV2,
};
use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_pad_ring_v2::ZwpTabletPadRingV2;
use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_pad_strip_v2::ZwpTabletPadStripV2;
use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_pad_v2::{self, ZwpTabletPadV2};
use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_seat_v2::{self, ZwpTabletSeatV2};
use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_tool_v2::{
    self, ButtonState, Type as ToolType, ZwpTabletToolV2,
};
use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_v2::ZwpTabletV2;

use crate::dpi::LogicalPosition;
use crate::event::{
    ElementState, MouseButton, TabletToolButton, TabletToolData, TabletToolKind, TabletToolPhase,
    TabletToolTilt, WindowEvent,
};
use crate::platform_impl::tablet_tool;
use crate::platform_impl::wayland::state::WinitState;
use crate::platform_impl::wayland::{self, DeviceId};
use crate::window::CursorIcon;

/// The tablet manager, and the cursor shape manager the tools' cursors are set through.
#[derive(Debug)]
pub struct TabletManager {
    manager: ZwpTabletManagerV2,
    cursor_shape_manager: Option<WpCursorShapeManagerV1>,
}

impl TabletManager {
    pub fn new(
        globals: &GlobalList,
        queue_handle: &QueueHandle<WinitState>,
    ) -> Result<Self, BindError> {
        // Version 1: the pad dials of version 2 carry nothing winit reports.
        let manager = globals.bind(queue_handle, 1..=1, GlobalData)?;
        let cursor_shape_manager = globals.bind(queue_handle, 1..=1, GlobalData).ok();
        Ok(Self { manager, cursor_shape_manager })
    }

    pub fn get_tablet_seat(
        &self,
        seat: &WlSeat,
        queue_handle: &QueueHandle<WinitState>,
    ) -> ZwpTabletSeatV2 {
        self.manager.get_tablet_seat(seat, queue_handle, ())
    }
}

/// The state of one tool, kept on its `zwp_tablet_tool_v2`.
#[derive(Debug, Default)]
pub struct ToolData {
    inner: Mutex<ToolState>,
}

#[derive(Debug, Default)]
struct ToolState {
    kind: TabletToolKind,
    data: TabletToolData,
    /// Surface-local, in logical pixels: the conversion to physical pixels happens with the
    /// window's scale at the frame.
    position: LogicalPosition<f64>,
    /// The surface the tool is in proximity of.
    surface: Option<WlSurface>,
    cursor_shape_device: Option<WpCursorShapeDeviceV1>,
    /// The events since the last `frame`.
    frame: PendingFrame,
}

#[derive(Debug, Default)]
struct PendingFrame {
    proximity_in: Option<(u32, WlSurface)>,
    proximity_out: bool,
    down: bool,
    up: bool,
    motion: bool,
    axes: bool,
    buttons: Vec<(TabletToolButton, bool)>,
}

impl Dispatch<ZwpTabletManagerV2, GlobalData, WinitState> for TabletManager {
    fn event(
        _: &mut WinitState,
        _: &ZwpTabletManagerV2,
        _: <ZwpTabletManagerV2 as Proxy>::Event,
        _: &GlobalData,
        _: &Connection,
        _: &QueueHandle<WinitState>,
    ) {
        unreachable!("zwp_tablet_manager_v2 has no events")
    }
}

impl Dispatch<ZwpTabletSeatV2, (), WinitState> for TabletManager {
    event_created_child!(WinitState, ZwpTabletSeatV2, [
        zwp_tablet_seat_v2::EVT_TABLET_ADDED_OPCODE => (ZwpTabletV2, ()),
        zwp_tablet_seat_v2::EVT_TOOL_ADDED_OPCODE => (ZwpTabletToolV2, Default::default()),
        zwp_tablet_seat_v2::EVT_PAD_ADDED_OPCODE => (ZwpTabletPadV2, ())
    ]);

    fn event(
        _: &mut WinitState,
        _: &ZwpTabletSeatV2,
        _: <ZwpTabletSeatV2 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<WinitState>,
    ) {
    }
}

impl Dispatch<ZwpTabletV2, (), WinitState> for TabletManager {
    fn event(
        _: &mut WinitState,
        tablet: &ZwpTabletV2,
        event: <ZwpTabletV2 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<WinitState>,
    ) {
        if let wayland_protocols::wp::tablet::zv2::client::zwp_tablet_v2::Event::Removed = event {
            tablet.destroy();
        }
    }
}

impl Dispatch<ZwpTabletPadV2, (), WinitState> for TabletManager {
    event_created_child!(WinitState, ZwpTabletPadV2, [
        zwp_tablet_pad_v2::EVT_GROUP_OPCODE => (ZwpTabletPadGroupV2, ())
    ]);

    fn event(
        _: &mut WinitState,
        pad: &ZwpTabletPadV2,
        event: <ZwpTabletPadV2 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<WinitState>,
    ) {
        if let zwp_tablet_pad_v2::Event::Removed = event {
            pad.destroy();
        }
    }
}

impl Dispatch<ZwpTabletPadGroupV2, (), WinitState> for TabletManager {
    event_created_child!(WinitState, ZwpTabletPadGroupV2, [
        zwp_tablet_pad_group_v2::EVT_RING_OPCODE => (ZwpTabletPadRingV2, ()),
        zwp_tablet_pad_group_v2::EVT_STRIP_OPCODE => (ZwpTabletPadStripV2, ())
    ]);

    fn event(
        _: &mut WinitState,
        _: &ZwpTabletPadGroupV2,
        _: <ZwpTabletPadGroupV2 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<WinitState>,
    ) {
    }
}

impl Dispatch<ZwpTabletPadRingV2, (), WinitState> for TabletManager {
    fn event(
        _: &mut WinitState,
        _: &ZwpTabletPadRingV2,
        _: <ZwpTabletPadRingV2 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<WinitState>,
    ) {
    }
}

impl Dispatch<ZwpTabletPadStripV2, (), WinitState> for TabletManager {
    fn event(
        _: &mut WinitState,
        _: &ZwpTabletPadStripV2,
        _: <ZwpTabletPadStripV2 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<WinitState>,
    ) {
    }
}

impl Dispatch<ZwpTabletToolV2, ToolData, WinitState> for TabletManager {
    fn event(
        state: &mut WinitState,
        tool: &ZwpTabletToolV2,
        event: <ZwpTabletToolV2 as Proxy>::Event,
        data: &ToolData,
        _: &Connection,
        queue_handle: &QueueHandle<WinitState>,
    ) {
        use zwp_tablet_tool_v2::Event;

        let mut inner = data.inner.lock().unwrap();
        let tool_state = &mut *inner;

        match event {
            Event::Type { tool_type: WEnum::Value(tool_type) } => {
                tool_state.kind = match tool_type {
                    ToolType::Pen => TabletToolKind::Pen,
                    ToolType::Eraser => TabletToolKind::Eraser,
                    ToolType::Brush => TabletToolKind::Brush,
                    ToolType::Pencil => TabletToolKind::Pencil,
                    ToolType::Airbrush => TabletToolKind::Airbrush,
                    ToolType::Finger => TabletToolKind::Finger,
                    ToolType::Mouse => TabletToolKind::Mouse,
                    ToolType::Lens => TabletToolKind::Lens,
                    _ => TabletToolKind::Pen,
                };
            },
            Event::ProximityIn { serial, surface, .. } => {
                tool_state.frame.proximity_in = Some((serial, surface));
            },
            Event::ProximityOut => tool_state.frame.proximity_out = true,
            Event::Down { .. } => {
                tool_state.data.buttons.set(TabletToolButton::Contact, true);
                tool_state.frame.down = true;
            },
            Event::Up => {
                tool_state.data.buttons.set(TabletToolButton::Contact, false);
                tool_state.frame.up = true;
            },
            Event::Motion { x, y } => {
                tool_state.position = LogicalPosition::new(x, y);
                tool_state.frame.motion = true;
            },
            Event::Pressure { pressure } => {
                tool_state.data.force = Some(tablet_tool::wayland::pressure(pressure));
                tool_state.frame.axes = true;
            },
            Event::Tilt { tilt_x, tilt_y } => {
                tool_state.data.tilt = Some(TabletToolTilt {
                    x: tablet_tool::tilt_degrees(tilt_x),
                    y: tablet_tool::tilt_degrees(tilt_y),
                });
                tool_state.frame.axes = true;
            },
            Event::Rotation { degrees } => {
                tool_state.data.twist = Some(tablet_tool::twist_degrees(degrees));
                tool_state.frame.axes = true;
            },
            Event::Slider { position } => {
                tool_state.data.tangential_force =
                    Some(tablet_tool::wayland::tangential_force(position));
                tool_state.frame.axes = true;
            },
            Event::Button { button, state: WEnum::Value(button_state), .. } => {
                let button = tablet_tool::wayland::button(button);
                let pressed = button_state == ButtonState::Pressed;
                tool_state.data.buttons.set(button, pressed);
                tool_state.frame.buttons.push((button, pressed));
            },
            Event::Frame { .. } => {
                let frame = std::mem::take(&mut tool_state.frame);
                tool_frame(state, tool, tool_state, frame, queue_handle);
            },
            Event::Removed => {
                if let Some(device) = tool_state.cursor_shape_device.take() {
                    device.destroy();
                }
                tool.destroy();
            },
            _ => (),
        }
    }
}

/// Emits the events of one frame of a tool.
fn tool_frame(
    state: &mut WinitState,
    tool: &ZwpTabletToolV2,
    tool_state: &mut ToolState,
    frame: PendingFrame,
    queue_handle: &QueueHandle<WinitState>,
) {
    let entered = frame.proximity_in.is_some();
    let mut enter_serial = None;
    if let Some((serial, surface)) = frame.proximity_in {
        tool_state.surface = Some(surface);
        enter_serial = Some(serial);
    }

    let Some(surface) = tool_state.surface.clone() else { return };
    if frame.proximity_out {
        tool_state.surface = None;
    }

    // The tool drives the window's own surface, and leaves the decorations to the pointer.
    match surface.data::<SurfaceData>() {
        Some(surface_data) if surface_data.parent_surface().is_none() => (),
        _ => return,
    }

    let window_id = wayland::make_wid(&surface);
    let (position, pointer_over_window, cursor) = match state.windows.get_mut().get(&window_id) {
        Some(window) => {
            let window = window.lock().unwrap();
            let position = tool_state.position.to_physical(window.scale_factor());
            let pointer_over_window =
                window.pointers.iter().any(|pointer| pointer.strong_count() > 0);
            (position, pointer_over_window, window.tablet_tool_cursor())
        },
        None => return,
    };

    if let Some(serial) = enter_serial {
        set_tool_cursor(state, tool, tool_state, serial, cursor, queue_handle);
    }

    let device_id = crate::event::DeviceId(crate::platform_impl::DeviceId::Wayland(DeviceId));
    let tablet_tool = |phase| WindowEvent::TabletTool {
        device_id,
        phase,
        position,
        kind: tool_state.kind,
        data: tool_state.data,
    };
    let mut events = Vec::new();

    if entered {
        events.push(tablet_tool(TabletToolPhase::Entered));
        // The window's pointer, when it is over the window too, owns the cursor's presence.
        if !pointer_over_window {
            events.push(WindowEvent::CursorEntered { device_id });
        }
        events.push(WindowEvent::CursorMoved { device_id, position });
    }

    let phase = if frame.down {
        Some(TabletToolPhase::Down)
    } else if frame.up {
        Some(TabletToolPhase::Up)
    } else if frame.motion || frame.axes || !frame.buttons.is_empty() {
        Some(TabletToolPhase::Moved)
    } else {
        None
    };
    if let Some(phase) = phase {
        events.push(tablet_tool(phase));
        if frame.motion && !entered {
            events.push(WindowEvent::CursorMoved { device_id, position });
        }
        if frame.down {
            events.push(WindowEvent::MouseInput {
                device_id,
                state: ElementState::Pressed,
                button: MouseButton::Left,
            });
        }
        for (button, pressed) in frame.buttons {
            let state = if pressed { ElementState::Pressed } else { ElementState::Released };
            events.push(WindowEvent::MouseInput { device_id, state, button: button.into() });
        }
        if frame.up {
            events.push(WindowEvent::MouseInput {
                device_id,
                state: ElementState::Released,
                button: MouseButton::Left,
            });
        }
    }

    if frame.proximity_out {
        events.push(tablet_tool(TabletToolPhase::Left));
        if !pointer_over_window {
            events.push(WindowEvent::CursorLeft { device_id });
        }
        // The axes of the next proximity start fresh; the kind stays with the tool.
        tool_state.data = TabletToolData::default();
    }

    for event in events {
        state.events_sink.push_window_event(event, window_id);
    }
}

/// Shows the window's cursor for the tool: the tool's own cursor is unset until a client sets it.
fn set_tool_cursor(
    state: &WinitState,
    tool: &ZwpTabletToolV2,
    tool_state: &mut ToolState,
    serial: u32,
    cursor: Option<CursorIcon>,
    queue_handle: &QueueHandle<WinitState>,
) {
    let Some(icon) = cursor else {
        tool.set_cursor(serial, None, 0, 0);
        return;
    };
    let Some(manager) = state.tablet_manager.as_ref().and_then(|m| m.cursor_shape_manager.as_ref())
    else {
        return;
    };
    let device = tool_state
        .cursor_shape_device
        .get_or_insert_with(|| manager.get_tablet_tool_v2(tool, queue_handle, GlobalData));
    device.set_shape(serial, cursor_icon_to_shape(icon));
}

fn cursor_icon_to_shape(cursor_icon: CursorIcon) -> Shape {
    match cursor_icon {
        CursorIcon::Default => Shape::Default,
        CursorIcon::ContextMenu => Shape::ContextMenu,
        CursorIcon::Help => Shape::Help,
        CursorIcon::Pointer => Shape::Pointer,
        CursorIcon::Progress => Shape::Progress,
        CursorIcon::Wait => Shape::Wait,
        CursorIcon::Cell => Shape::Cell,
        CursorIcon::Crosshair => Shape::Crosshair,
        CursorIcon::Text => Shape::Text,
        CursorIcon::VerticalText => Shape::VerticalText,
        CursorIcon::Alias => Shape::Alias,
        CursorIcon::Copy => Shape::Copy,
        CursorIcon::Move => Shape::Move,
        CursorIcon::NoDrop => Shape::NoDrop,
        CursorIcon::NotAllowed => Shape::NotAllowed,
        CursorIcon::Grab => Shape::Grab,
        CursorIcon::Grabbing => Shape::Grabbing,
        CursorIcon::EResize => Shape::EResize,
        CursorIcon::NResize => Shape::NResize,
        CursorIcon::NeResize => Shape::NeResize,
        CursorIcon::NwResize => Shape::NwResize,
        CursorIcon::SResize => Shape::SResize,
        CursorIcon::SeResize => Shape::SeResize,
        CursorIcon::SwResize => Shape::SwResize,
        CursorIcon::WResize => Shape::WResize,
        CursorIcon::EwResize => Shape::EwResize,
        CursorIcon::NsResize => Shape::NsResize,
        CursorIcon::NeswResize => Shape::NeswResize,
        CursorIcon::NwseResize => Shape::NwseResize,
        CursorIcon::ColResize => Shape::ColResize,
        CursorIcon::RowResize => Shape::RowResize,
        CursorIcon::AllScroll => Shape::AllScroll,
        CursorIcon::ZoomIn => Shape::ZoomIn,
        CursorIcon::ZoomOut => Shape::ZoomOut,
        _ => Shape::Default,
    }
}

delegate_dispatch!(WinitState: [ZwpTabletManagerV2: GlobalData] => TabletManager);
delegate_dispatch!(WinitState: [ZwpTabletSeatV2: ()] => TabletManager);
delegate_dispatch!(WinitState: [ZwpTabletV2: ()] => TabletManager);
delegate_dispatch!(WinitState: [ZwpTabletToolV2: ToolData] => TabletManager);
delegate_dispatch!(WinitState: [ZwpTabletPadV2: ()] => TabletManager);
delegate_dispatch!(WinitState: [ZwpTabletPadGroupV2: ()] => TabletManager);
delegate_dispatch!(WinitState: [ZwpTabletPadRingV2: ()] => TabletManager);
delegate_dispatch!(WinitState: [ZwpTabletPadStripV2: ()] => TabletManager);
