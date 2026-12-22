//! The panel icon: org.kde.StatusNotifierItem, with its menu as com.canonical.dbusmenu.
use crate::APP_ID;
use crate::i18n::t;
use gtk::glib::{Variant, variant::ObjectPath};
use gtk::{gio, glib, prelude::*};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

const ITEM: &str = "/StatusNotifierItem";
const MENU: &str = "/StatusNotifierItem/Menu";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";

const XML: &str = r#"<node>
<interface name="org.kde.StatusNotifierItem">
  <property name="Category" type="s" access="read"/>
  <property name="Id" type="s" access="read"/>
  <property name="Title" type="s" access="read"/>
  <property name="Status" type="s" access="read"/>
  <property name="IconName" type="s" access="read"/>
  <property name="ItemIsMenu" type="b" access="read"/>
  <property name="Menu" type="o" access="read"/>
  <method name="Activate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
  <method name="SecondaryActivate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
  <method name="ContextMenu"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
  <method name="Scroll"><arg type="i" direction="in"/><arg type="s" direction="in"/></method>
  <method name="ProvideXdgActivationToken"><arg type="s" direction="in"/></method>
</interface>
<interface name="com.canonical.dbusmenu">
  <property name="Version" type="u" access="read"/>
  <property name="TextDirection" type="s" access="read"/>
  <property name="Status" type="s" access="read"/>
  <property name="IconThemePath" type="as" access="read"/>
  <method name="GetLayout">
    <arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="as" direction="in"/>
    <arg type="u" direction="out"/><arg type="(ia{sv}av)" direction="out"/>
  </method>
  <method name="GetGroupProperties">
    <arg type="ai" direction="in"/><arg type="as" direction="in"/><arg type="a(ia{sv})" direction="out"/>
  </method>
  <method name="GetProperty">
    <arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/>
  </method>
  <method name="Event">
    <arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="in"/><arg type="u" direction="in"/>
  </method>
  <method name="EventGroup"><arg type="a(isvu)" direction="in"/><arg type="ai" direction="out"/></method>
  <method name="AboutToShow"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
  <method name="AboutToShowGroup">
    <arg type="ai" direction="in"/><arg type="ai" direction="out"/><arg type="ai" direction="out"/>
  </method>
  <signal name="LayoutUpdated"><arg type="u"/><arg type="i"/></signal>
</interface>
</node>"#;

#[derive(Clone, Copy)]
pub enum Mark {
    Check(bool),
    Radio(bool),
}

pub struct Entry {
    /// Separators have none until the menu is numbered.
    id: i32,
    label: Option<String>,
    enabled: bool,
    mark: Option<Mark>,
    children: Vec<Entry>,
}

type Props = HashMap<String, Variant>;

impl Entry {
    pub fn new(id: i32, label: String) -> Self {
        Entry { id, label: Some(label), enabled: true, mark: None, children: vec![] }
    }
    pub fn separator() -> Self {
        Entry { id: 0, label: None, enabled: true, mark: None, children: vec![] }
    }
    pub fn mark(self, m: Mark) -> Self {
        Entry { mark: Some(m), ..self }
    }
    pub fn enabled(self, enabled: bool) -> Self {
        Entry { enabled, ..self }
    }
    pub fn children(self, children: Vec<Entry>) -> Self {
        Entry { children, ..self }
    }

    fn props(&self) -> Props {
        let mut p = Props::new();
        let mut put = |k: &str, v: Variant| p.insert(k.into(), v);
        match &self.label {
            // An underscore would mark a mnemonic.
            Some(l) => put("label", l.replace('_', "__").to_variant()),
            None => put("type", "separator".to_variant()),
        };
        put("enabled", self.enabled.to_variant());
        if let Some(m) = self.mark {
            let (kind, on) = match m {
                Mark::Check(on) => ("checkmark", on),
                Mark::Radio(on) => ("radio", on),
            };
            put("toggle-type", kind.to_variant());
            put("toggle-state", (on as i32).to_variant());
        }
        if !self.children.is_empty() {
            put("children-display", "submenu".to_variant());
        }
        p
    }

    fn layout(&self, depth: i32) -> Variant {
        let kids: Vec<Variant> =
            if depth == 0 { vec![] } else { self.children.iter().map(|c| c.layout(depth - 1)).collect() };
        (self.id, self.props(), kids).to_variant()
    }

    fn find(&self, id: i32) -> Option<&Entry> {
        if self.id == id { Some(self) } else { self.children.iter().find_map(|c| c.find(id)) }
    }

    fn collect<'a>(&'a self, out: &mut Vec<&'a Entry>) {
        out.push(self);
        self.children.iter().for_each(|c| c.collect(out));
    }
}

fn root(entries: Vec<Entry>) -> Entry {
    let mut r = Entry::new(0, String::new()).children(entries);
    for (i, e) in r.children.iter_mut().filter(|e| e.label.is_none()).enumerate() {
        e.id = 1000 + i as i32;
    }
    r
}

pub struct Item {
    menu: Box<dyn Fn() -> Vec<Entry>>,
    clicked: Box<dyn Fn(i32, Option<String>)>,
    /// Lets the window we open take the focus.
    token: RefCell<Option<String>>,
    revision: Cell<u32>,
}

impl Item {
    /// The first menu entry is also what a double click on the icon does.
    pub fn export(
        bus: &gio::DBusConnection,
        menu: impl Fn() -> Vec<Entry> + 'static,
        clicked: impl Fn(i32, Option<String>) + 'static,
    ) -> Result<(), glib::Error> {
        let me = Rc::new(Item {
            menu: Box::new(menu),
            clicked: Box::new(clicked),
            token: Default::default(),
            revision: Cell::new(1),
        });
        let node = gio::DBusNodeInfo::for_xml(XML)?;
        for (path, name) in [(ITEM, "org.kde.StatusNotifierItem"), (MENU, "com.canonical.dbusmenu")] {
            let i = me.clone();
            bus.register_object(path, &node.lookup_interface(name).expect("declared above"))
                .method_call(move |bus, _, _, _, method, args, call| {
                    call.return_value(i.call(&bus, method, &args).as_ref());
                })
                .property(|_, _, _, _, name| property(name))
                .build()?;
        }
        // Registers again whenever the panel restarts.
        gio::bus_watch_name_on_connection(
            bus,
            WATCHER,
            gio::BusNameWatcherFlags::NONE,
            |bus, _, _| {
                glib::spawn_future_local(async move {
                    let r = bus
                        .call_future(
                            Some(WATCHER),
                            "/StatusNotifierWatcher",
                            WATCHER,
                            "RegisterStatusNotifierItem",
                            Some(&(ITEM,).to_variant()),
                            None,
                            gio::DBusCallFlags::NONE,
                            -1,
                        )
                        .await;
                    if let Err(e) = r {
                        eprintln!("gozcu: the panel refused the icon: {e}");
                    }
                });
            },
            |_, _| {},
        );
        Ok(())
    }

    fn event(&self, bus: &gio::DBusConnection, id: i32, kind: &str) {
        if kind != "clicked" {
            return;
        }
        (self.clicked)(id, self.token.take());
        self.revision.set(self.revision.get() + 1);
        let changed = (self.revision.get(), 0).to_variant();
        let _ = bus.emit_signal(None, MENU, "com.canonical.dbusmenu", "LayoutUpdated", Some(&changed));
    }

    fn call(&self, bus: &gio::DBusConnection, method: &str, args: &Variant) -> Option<Variant> {
        let menu = || root((self.menu)());
        match method {
            "Activate" => {
                if let Some(e) = menu().children.first() {
                    self.event(bus, e.id, "clicked");
                }
                None
            }
            "ProvideXdgActivationToken" => {
                *self.token.borrow_mut() = args.get::<(String,)>().map(|a| a.0).filter(|t| !t.is_empty());
                None
            }
            "GetLayout" => {
                let (parent, depth, _) = args.get::<(i32, i32, Vec<String>)>()?;
                let m = menu();
                let l = m.find(parent).unwrap_or(&m).layout(depth);
                Some(Variant::tuple_from_iter([self.revision.get().to_variant(), l]))
            }
            "GetGroupProperties" => {
                let (ids, _) = args.get::<(Vec<i32>, Vec<String>)>()?;
                let (m, mut all) = (menu(), Vec::new());
                m.collect(&mut all);
                all.retain(|e| ids.is_empty() || ids.contains(&e.id));
                Some((all.iter().map(|e| (e.id, e.props())).collect::<Vec<_>>(),).to_variant())
            }
            "GetProperty" => {
                let (id, name) = args.get::<(i32, String)>()?;
                let v = menu().find(id).and_then(|e| e.props().remove(&name));
                Some((v.unwrap_or_else(|| "".to_variant()),).to_variant())
            }
            "Event" => {
                let (id, kind, _, _) = args.get::<(i32, String, Variant, u32)>()?;
                self.event(bus, id, &kind);
                None
            }
            "EventGroup" => {
                for (id, kind, _, _) in args.get::<(Vec<(i32, String, Variant, u32)>,)>()?.0 {
                    self.event(bus, id, &kind);
                }
                Some((Vec::<i32>::new(),).to_variant())
            }
            // Dragging the graph changes the menu too, so ask again whenever it opens. Not for a submenu, which
            // was just read with the rest: GNOME's panel rebuilds it on every update and so closes it at once.
            "AboutToShow" => Some((args.get::<(i32,)>()?.0 == 0,).to_variant()),
            "AboutToShowGroup" => Some((Vec::<i32>::new(), Vec::<i32>::new()).to_variant()),
            _ => None,
        }
    }
}

fn property(name: &str) -> Variant {
    match name {
        "Category" => "Hardware".to_variant(),
        "Id" => "gozcu".to_variant(),
        "Title" => t("Gözcü").to_variant(),
        "Status" => "Active".to_variant(),
        "IconName" => format!("{APP_ID}-symbolic").to_variant(),
        "ItemIsMenu" => false.to_variant(),
        "Menu" => ObjectPath::try_from(MENU).expect("valid path").to_variant(),
        "Version" => 3u32.to_variant(),
        "TextDirection" => "ltr".to_variant(),
        _ => Vec::<String>::new().to_variant(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_matches_the_protocol() {
        let m = root(vec![
            Entry::new(1, "a_b".into()),
            Entry::separator(),
            Entry::new(2, "c".into()).children(vec![Entry::new(3, "d".into()).mark(Mark::Radio(true))]),
        ]);
        assert_eq!(m.layout(-1).type_().as_str(), "(ia{sv}av)");
        assert_eq!(m.layout(0).child_value(2).n_children(), 0);
        assert_eq!(m.children[1].id, 1000);
        assert_eq!(m.children[0].props()["label"].str(), Some("a__b"));
        assert_eq!(m.find(3).unwrap().props()["toggle-state"].get::<i32>(), Some(1));
        assert!(gio::DBusNodeInfo::for_xml(XML).is_ok());
        for l in XML.lines().filter(|l| l.contains("<property")) {
            let q: Vec<&str> = l.split('"').collect();
            assert_eq!(property(q[1]).type_().as_str(), q[3], "{}", q[1]);
        }
    }
}
