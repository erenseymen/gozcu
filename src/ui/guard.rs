//! Settings of the memory guard (`crate::guard`).
use super::Ctx;
use crate::guard::{self, Free, Program, Rules};
use crate::i18n::{t, tf};
use crate::{actions, fmt};
use adw::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

#[derive(Clone, Copy)]
enum List {
    First,
    Never,
}

impl List {
    fn of(self, r: &mut Rules) -> &mut Vec<String> {
        match self {
            List::First => &mut r.first,
            List::Never => &mut r.never,
        }
    }
}

struct Dialog {
    ctx: Rc<Ctx>,
    root: adw::PreferencesDialog,
    settings: super::Settings,
    rules: RefCell<Rules>,
    mem: adw::SpinRow,
    swap: adw::SpinRow,
    next: adw::ActionRow,
    lists: [(List, adw::ExpanderRow, RefCell<Vec<gtk::Widget>>); 2],
    recent: adw::PreferencesGroup,
    recent_rows: RefCell<Vec<adw::ActionRow>>,
    seen: Cell<Option<usize>>,
}

fn icon_button(icon: &str, tip: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tip)
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build()
}

fn describe(p: Option<Program>) -> String {
    match p {
        Some(p) => format!("{} · {}", p.title(), fmt::bytes(p.mem as f64)),
        None => t("Nothing suitable is running"),
    }
}

impl Dialog {
    fn change(self: &Rc<Self>, f: impl FnOnce(&mut Rules)) {
        let old = self.rules.borrow().clone();
        f(&mut self.rules.borrow_mut());
        if *self.rules.borrow() != old {
            self.rules.borrow().save(&self.settings);
            self.refresh();
        }
    }

    /// What changes while the dialog is open.
    fn refresh(self: &Rc<Self>) {
        let (rules, weak) = (self.rules.borrow().clone(), Rc::downgrade(self));
        glib::spawn_future_local(async move {
            let r = rules.clone();
            let got = gio::spawn_blocking(move || (Free::now(), guard::next(&r), guard::closed())).await;
            let (Some(d), Ok((free, next, closed))) = (weak.upgrade(), got) else { return };
            // Something was changed in the meantime, and that asked again.
            if *d.rules.borrow() != rules {
                return;
            }
            d.next.set_subtitle(&describe(next));
            if let Some(f) = free {
                let part = |total: u64, pct: u32| fmt::bytes(total as f64 * pct as f64 / 100.0);
                let now = |v: u64| fmt::bytes(v as f64);
                d.mem.set_subtitle(&tf("{} on this computer. Free now: {}", &[&part(f.total, rules.mem), &now(f.avail)]));
                d.swap.set_subtitle(&if f.swap_total == 0 {
                    t("This computer has no swap")
                } else if rules.swap >= 100 {
                    t("Swap is not taken into account")
                } else {
                    tf("{} on this computer. Free now: {}", &[&part(f.swap_total, rules.swap), &now(f.swap)])
                });
            }
            if d.seen.replace(Some(closed.len())) != Some(closed.len()) {
                d.fill_recent(&closed);
            }
        });
    }

    fn fill_recent(&self, closed: &[(f64, u64, String)]) {
        for r in self.recent_rows.take() {
            self.recent.remove(&r);
        }
        self.recent.set_visible(!closed.is_empty());
        for (at, mem, name) in closed.iter().rev().take(5) {
            let r = adw::ActionRow::builder()
                .use_markup(false)
                .title(name)
                .subtitle(format!("{} · {}", fmt::moment(*at), fmt::bytes(*mem as f64)))
                .build();
            self.recent.add(&r);
            self.recent_rows.borrow_mut().push(r);
        }
    }

    fn fill_list(self: &Rc<Self>, list: List) {
        let (_, row, shown) = &self.lists[list as usize];
        for w in shown.take() {
            row.remove(&w);
        }
        let names = list.of(&mut self.rules.borrow_mut()).clone();
        row.set_subtitle(&if names.is_empty() { t("None") } else { names.join(", ") });
        let add = |w: gtk::Widget| {
            row.add_row(&w);
            shown.borrow_mut().push(w);
        };
        for n in names {
            let r = adw::ActionRow::builder().use_markup(false).title(&n).build();
            let b = icon_button("user-trash-symbolic", &t("Remove from the List"));
            let weak = Rc::downgrade(self);
            b.connect_clicked(move |_| {
                if let Some(d) = weak.upgrade() {
                    d.change(|r| list.of(r).retain(|x| *x != n));
                    d.fill_list(list);
                }
            });
            r.add_suffix(&b);
            add(r.upcast());
        }
        let r = adw::ButtonRow::builder().title(t("Add a Program…")).start_icon_name("list-add-symbolic").build();
        let weak = Rc::downgrade(self);
        r.connect_activated(move |_| {
            if let Some(d) = weak.upgrade() {
                d.choose(list);
            }
        });
        add(r.upcast());
    }

    fn put(self: &Rc<Self>, list: List, name: &str) {
        self.change(|r| {
            // A program cannot be on both lists.
            for l in [List::First, List::Never] {
                l.of(r).retain(|x| !x.eq_ignore_ascii_case(name));
            }
            list.of(r).push(name.to_string());
        });
        self.fill_list(List::First);
        self.fill_list(List::Never);
    }

    /// Running programs to pick from; any other name can be typed.
    fn choose(self: &Rc<Self>, list: List) {
        let me = glib::user_name();
        let snap = self.ctx.snap.borrow().clone();
        let mut sum: HashMap<&str, u64> = HashMap::new();
        for p in snap.procs.iter().filter(|p| !p.kernel && *p.user == *me.to_string_lossy()) {
            if !guard::untouchable(&p.name, p.pid) {
                *sum.entry(&p.name).or_default() += p.mem + p.swap;
            }
        }
        let taken = list.of(&mut self.rules.borrow_mut()).clone();
        let mut running: Vec<(String, u64)> = sum.into_iter().map(|(n, m)| (n.to_string(), m)).collect();
        running.retain(|r| !taken.iter().any(|x| x.eq_ignore_ascii_case(&r.0)));
        running.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let search = gtk::SearchEntry::builder().placeholder_text(t("Search or type a name")).build();
        let rows = gtk::ListBox::builder()
            .css_classes(["boxed-list"])
            .selection_mode(gtk::SelectionMode::None)
            .valign(gtk::Align::Start)
            .build();
        let body = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).build();
        for set in [gtk::Box::set_margin_top, gtk::Box::set_margin_bottom, gtk::Box::set_margin_start, gtk::Box::set_margin_end] {
            set(&body, 12);
        }
        body.append(&search);
        body.append(&rows);
        let view = adw::ToolbarView::builder()
            .content(&gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&body).build())
            .build();
        view.add_top_bar(&adw::HeaderBar::new());
        let page = adw::NavigationPage::builder().title(t("Add a Program")).child(&view).build();

        let shown: Rc<RefCell<Vec<String>>> = Default::default();
        let (s, l) = (shown.clone(), rows.clone());
        let fill = move |q: &str| {
            let q = q.trim().replace(';', "");
            l.remove_all();
            let mut names = Vec::new();
            let mut add = |name: &str, sub: String| {
                let r = adw::ActionRow::builder().use_markup(false).title(name).subtitle(sub).activatable(true).build();
                r.add_suffix(&gtk::Image::from_icon_name("list-add-symbolic"));
                l.append(&r);
                names.push(name.to_string());
            };
            for (n, mem) in running.iter().filter(|r| r.0.to_lowercase().contains(&q.to_lowercase())).take(50) {
                add(n, fmt::bytes(*mem as f64));
            }
            if !q.is_empty() && !running.iter().any(|r| r.0.eq_ignore_ascii_case(&q)) {
                add(&q, t("Not running now"));
            }
            *s.borrow_mut() = names;
        };
        fill("");
        search.connect_search_changed(move |e| fill(&e.text()));
        let l = rows.clone();
        search.connect_activate(move |_| {
            if let Some(r) = l.row_at_index(0) {
                l.emit_by_name::<()>("row-activated", &[&r]);
            }
        });
        let weak = Rc::downgrade(self);
        rows.connect_row_activated(move |_, r| {
            let name = shown.borrow().get(r.index() as usize).cloned();
            if let (Some(d), Some(n)) = (weak.upgrade(), name) {
                d.root.pop_subpage();
                d.put(list, &n);
            }
        });
        self.root.push_subpage(&page);
        search.grab_focus();
    }
}

/// earlyoom does the same job; with both on, two programs could be closed where one is enough.
fn rival(d: &Rc<Dialog>) -> adw::PreferencesGroup {
    const UNIT: &str = "earlyoom.service";
    let group = adw::PreferencesGroup::builder().visible(false).build();
    let row = adw::ActionRow::builder()
        .title(t("earlyoom is also on"))
        .subtitle(t("It does the same job. With both on, two programs could be closed where one is enough."))
        .css_classes(["finding-warning"])
        .build();
    row.add_prefix(&gtk::Image::builder().icon_name("dialog-warning-symbolic").css_classes(["sev"]).build());
    let off = gtk::Button::builder().label(t("Turn Off earlyoom")).valign(gtk::Align::Center).build();
    row.add_suffix(&off);
    group.add(&row);
    let g = group.clone();
    let check = move || {
        let g = g.clone();
        glib::spawn_future_local(async move {
            let on = gio::spawn_blocking(|| actions::systemctl(false, &["is-active", UNIT]).is_ok()).await;
            g.set_visible(on.unwrap_or(false));
        });
    };
    check();
    let weak = Rc::downgrade(d);
    off.connect_clicked(move |b| {
        let (b, check, weak) = (b.clone(), check.clone(), weak.clone());
        b.set_sensitive(false);
        glib::spawn_future_local(async move {
            let r = gio::spawn_blocking(|| actions::systemctl(false, &["disable", "--now", UNIT])).await;
            if let (Err(e), Some(d)) = (r.unwrap_or_else(|_| Err("panic".into())), weak.upgrade()) {
                let text = tf("Could not change the setting: {}", &[&e]);
                d.root.add_toast(adw::Toast::builder().title(text).use_markup(false).build());
            }
            b.set_sensitive(true);
            check();
        });
    });
    group
}

pub fn dialog(ctx: &Rc<Ctx>) {
    let Some(win) = ctx.window.upgrade() else { return };
    let settings = super::Settings::load(guard::FILE);
    let rules = Rules::load(&settings);
    let expander = |title: String| adw::ExpanderRow::builder().use_markup(false).title(title).build();
    let d = Rc::new(Dialog {
        ctx: ctx.clone(),
        root: adw::PreferencesDialog::builder().title(t("Memory Guard")).content_width(560).content_height(680).build(),
        settings,
        mem: adw::SpinRow::with_range(1.0, 50.0, 1.0),
        swap: adw::SpinRow::with_range(0.0, 100.0, 5.0),
        rules: RefCell::new(rules.clone()),
        next: adw::ActionRow::builder().use_markup(false).title(t("Would be closed now")).build(),
        lists: [
            (List::First, expander(t("Close These First")), Default::default()),
            (List::Never, expander(t("Never Close These")), Default::default()),
        ],
        recent: adw::PreferencesGroup::builder().title(t("Closed Recently")).visible(false).build(),
        recent_rows: Default::default(),
        seen: Cell::new(None),
    });

    let page = adw::PreferencesPage::new();
    let main = adw::PreferencesGroup::new();
    let on = gtk::Switch::builder().valign(gtk::Align::Center).action_name("win.guard").build();
    let row = adw::ActionRow::builder()
        .title(t("Close a Program When Memory Runs Out"))
        .subtitle(t("Keeps the computer from freezing. Unsaved work in the closed program is lost."))
        .activatable_widget(&on)
        .build();
    row.add_suffix(&on);
    main.add(&row);
    page.add(&main);
    page.add(&rival(&d));

    let when = adw::PreferencesGroup::builder()
        .title(t("When"))
        .description(t("Both must be true. At half of these values the program is forced to close at once."))
        .build();
    d.mem.set_title(&t("Free memory is below (%)"));
    d.swap.set_title(&t("Free swap is below (%)"));
    d.mem.set_value(rules.mem as f64);
    d.swap.set_value(rules.swap as f64);
    let weak = Rc::downgrade(&d);
    d.mem.connect_value_notify(move |r| {
        if let Some(d) = weak.upgrade() {
            d.change(|x| x.mem = r.value() as u32);
        }
    });
    let weak = Rc::downgrade(&d);
    d.swap.connect_value_notify(move |r| {
        if let Some(d) = weak.upgrade() {
            d.change(|x| x.swap = r.value() as u32);
        }
    });
    when.add(&d.mem);
    when.add(&d.swap);
    page.add(&when);

    let which = adw::PreferencesGroup::builder()
        .title(t("Which"))
        .description(t(
            "The one that frees the most memory; those to close first are preferred unless another uses far more. The desktop, system services and other users' programs are never closed.",
        ))
        .build();
    which.add(&d.next);
    for (list, row, _) in &d.lists {
        which.add(row);
        d.fill_list(*list);
    }
    page.add(&which);
    page.add(&d.recent);
    d.root.add(&page);

    d.refresh();
    let weak = Rc::downgrade(&d);
    glib::timeout_add_local(Duration::from_secs(2), move || {
        let Some(d) = weak.upgrade() else { return glib::ControlFlow::Break };
        d.refresh();
        glib::ControlFlow::Continue
    });
    // Closing the dialog drops the last strong reference.
    let keep = RefCell::new(Some(d.clone()));
    d.root.connect_closed(move |_| {
        keep.take();
    });
    d.root.present(Some(&win));
}
