// SPDX-License-Identifier: AGPL-3.0-or-later
//! StatusNotifierItem integration without a GTK 3 indicator dependency.

#[cfg(windows)]
#[path = "tray_windows.rs"]
mod imp;
#[cfg(windows)]
pub use imp::*;

#[cfg(unix)]
use std::collections::HashMap;
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(unix)]
use adw::prelude::*;
#[cfg(unix)]
use glib::variant::{ObjectPath, ToVariant};
#[cfg(unix)]
use gtk::{gio, glib};

#[cfg(unix)]
static TRIGGERS_PAUSED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
const ITEM_XML: &str = r#"<node><interface name="org.kde.StatusNotifierItem">
<method name="Activate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
<method name="ContextMenu"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
<method name="SecondaryActivate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
<method name="Scroll"><arg type="i" direction="in"/><arg type="s" direction="in"/></method>
<property name="Category" type="s" access="read"/><property name="Id" type="s" access="read"/>
<property name="Title" type="s" access="read"/><property name="Status" type="s" access="read"/>
<property name="IconName" type="s" access="read"/><property name="ItemIsMenu" type="b" access="read"/>
<property name="Menu" type="o" access="read"/>
</interface></node>"#;

#[cfg(unix)]
const MENU_XML: &str = r#"<node><interface name="com.canonical.dbusmenu">
<method name="GetLayout"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="as" direction="in"/><arg type="u" direction="out"/><arg type="(ia{sv}av)" direction="out"/></method>
<method name="GetGroupProperties"><arg type="ai" direction="in"/><arg type="as" direction="in"/><arg type="a(ia{sv})" direction="out"/></method>
<method name="GetProperty"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>
<method name="Event"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="in"/><arg type="u" direction="in"/></method>
<method name="EventGroup"><arg type="a(isvu)" direction="in"/><arg type="ai" direction="out"/></method>
<method name="AboutToShow"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
<method name="AboutToShowGroup"><arg type="ai" direction="in"/><arg type="ai" direction="out"/><arg type="ai" direction="out"/></method>
<property name="Version" type="u" access="read"/><property name="TextDirection" type="s" access="read"/>
<property name="Status" type="s" access="read"/><property name="IconThemePath" type="as" access="read"/>
<signal name="LayoutUpdated"><arg type="u"/><arg type="i"/></signal><signal name="ItemsPropertiesUpdated"><arg type="a(ia{sv})"/><arg type="a(ias)"/></signal>
</interface></node>"#;

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerStatus {
    Active,
    Paused,
    WaylandUnavailable,
}

#[cfg(unix)]
pub fn trigger_status() -> TriggerStatus {
    if entropy_desktop::platform::is_wayland_session() {
        TriggerStatus::WaylandUnavailable
    } else if TRIGGERS_PAUSED.load(Ordering::Relaxed) {
        TriggerStatus::Paused
    } else {
        TriggerStatus::Active
    }
}

#[cfg(unix)]
pub fn set_triggers_paused(paused: bool) {
    TRIGGERS_PAUSED.store(paused, Ordering::Relaxed);
}

#[cfg(unix)]
pub fn triggers_paused() -> bool {
    entropy_desktop::platform::is_wayland_session() || TRIGGERS_PAUSED.load(Ordering::Relaxed)
}

#[cfg(unix)]
fn item_properties(id: i32) -> HashMap<String, glib::Variant> {
    let mut properties = HashMap::new();
    let status = trigger_status();
    let (label, enabled) = match id {
        1 => ("Open Entropy", true),
        2 => match status {
            TriggerStatus::WaylandUnavailable => ("Global triggers unavailable on Wayland", false),
            TriggerStatus::Active | TriggerStatus::Paused => ("Pause wheel triggers", true),
        },
        3 => ("Processing History", true),
        4 => ("Settings", true),
        5 => ("Quit", true),
        _ => ("Entropy", true),
    };
    properties.insert("label".into(), label.to_variant());
    properties.insert("enabled".into(), enabled.to_variant());
    properties.insert("visible".into(), true.to_variant());
    if id == 2 && status != TriggerStatus::WaylandUnavailable {
        properties.insert("toggle-type".into(), "checkmark".to_variant());
        properties.insert(
            "toggle-state".into(),
            i32::from(TRIGGERS_PAUSED.load(Ordering::Relaxed)).to_variant(),
        );
    }
    properties
}

#[cfg(unix)]
fn menu_item(id: i32) -> glib::Variant {
    let children = glib::Variant::array_from_iter::<glib::Variant>(std::iter::empty());
    glib::Variant::tuple_from_iter([id.to_variant(), item_properties(id).to_variant(), children])
}

#[cfg(unix)]
fn menu_layout() -> glib::Variant {
    let children = glib::Variant::array_from_iter::<glib::Variant>(
        (1..=5).map(|id| glib::Variant::from_variant(&menu_item(id))),
    );
    glib::Variant::tuple_from_iter([0i32.to_variant(), item_properties(0).to_variant(), children])
}

#[cfg(unix)]
fn activate_menu_item(app: &adw::Application, id: i32) {
    match id {
        1 => app.activate(),
        2 => {
            if !entropy_desktop::platform::is_wayland_session() {
                TRIGGERS_PAUSED.fetch_xor(true, Ordering::Relaxed);
            }
        }
        3 => {
            crate::app::open_history_window(app);
        }
        4 => {
            app.activate();
            if let Some(window) = app.active_window() {
                let _ = window.activate_action("settings", None);
            }
        }
        5 => app.quit(),
        _ => {}
    }
}

#[cfg(unix)]
pub fn install(app: &adw::Application) -> Result<(), glib::Error> {
    let connection = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
    let item_info = gio::DBusNodeInfo::for_xml(ITEM_XML)?
        .lookup_interface("org.kde.StatusNotifierItem")
        .expect("StatusNotifierItem XML interface");
    let app_for_item = app.clone();
    connection
        .register_object("/StatusNotifierItem", &item_info)
        .method_call(move |_, _, _, _, method, _, invocation| {
            if matches!(method, "Activate" | "SecondaryActivate") {
                app_for_item.activate();
            }
            invocation.return_value(Some(&().to_variant()));
        })
        .property(|_, _, _, _, property| match property {
            "Category" => "ApplicationStatus".to_variant(),
            "Id" => "entropy".to_variant(),
            "Title" => "Entropy".to_variant(),
            "Status" => "Active".to_variant(),
            "IconName" => "io.entropy.Entropy".to_variant(),
            "ItemIsMenu" => false.to_variant(),
            "Menu" => ObjectPath::try_from("/MenuBar")
                .expect("valid path")
                .to_variant(),
            _ => "".to_variant(),
        })
        .build()?;

    let menu_info = gio::DBusNodeInfo::for_xml(MENU_XML)?
        .lookup_interface("com.canonical.dbusmenu")
        .expect("dbusmenu XML interface");
    let app_for_menu = app.clone();
    connection
        .register_object("/MenuBar", &menu_info)
        .method_call(move |_, _, _, _, method, parameters, invocation| {
            let response = match method {
                "GetLayout" => glib::Variant::tuple_from_iter([1u32.to_variant(), menu_layout()]),
                "GetGroupProperties" => {
                    let rows =
                        glib::Variant::array_from_iter::<(i32, HashMap<String, glib::Variant>)>(
                            (1..=4).map(|id| (id, item_properties(id)).to_variant()),
                        );
                    glib::Variant::tuple_from_iter([rows])
                }
                "GetProperty" => {
                    let id = parameters.child_get::<i32>(0);
                    let name = parameters.child_get::<String>(1);
                    let value = item_properties(id)
                        .remove(&name)
                        .unwrap_or_else(|| "".to_variant());
                    glib::Variant::tuple_from_iter([glib::Variant::from_variant(&value)])
                }
                "Event" => {
                    let id = parameters.child_get::<i32>(0);
                    let event = parameters.child_get::<String>(1);
                    if event == "clicked" {
                        activate_menu_item(&app_for_menu, id);
                    }
                    ().to_variant()
                }
                "EventGroup" => (Vec::<i32>::new(),).to_variant(),
                "AboutToShow" => (false,).to_variant(),
                "AboutToShowGroup" => (Vec::<i32>::new(), Vec::<i32>::new()).to_variant(),
                _ => ().to_variant(),
            };
            invocation.return_value(Some(&response));
        })
        .property(|_, _, _, _, property| match property {
            "Version" => 4u32.to_variant(),
            "TextDirection" => "ltr".to_variant(),
            "Status" => "normal".to_variant(),
            "IconThemePath" => Vec::<String>::new().to_variant(),
            _ => "".to_variant(),
        })
        .build()?;

    connection.call(
        Some("org.kde.StatusNotifierWatcher"),
        "/StatusNotifierWatcher",
        "org.kde.StatusNotifierWatcher",
        "RegisterStatusNotifierItem",
        Some(&("/StatusNotifierItem",).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        1_000,
        gio::Cancellable::NONE,
        |_| {},
    );
    Ok(())
}
