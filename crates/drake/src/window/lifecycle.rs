use gtk4::glib;

thread_local! {
    static LIVE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static EVER: std::cell::RefCell<Vec<glib::WeakRef<super::DrakeWindow>>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static COMPONENTS: std::cell::RefCell<Vec<(&'static str, Held)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

enum Held {
    Widget(glib::WeakRef<gtk4::Widget>),
    Rc(std::rc::Weak<dyn std::any::Any>),
}

pub(crate) fn component(name: &'static str, widget: &impl glib::prelude::IsA<gtk4::Widget>) {
    let weak = glib::prelude::ObjectExt::downgrade(
        glib::prelude::Cast::upcast_ref::<gtk4::Widget>(widget),
    );
    COMPONENTS.with(|c| c.borrow_mut().push((name, Held::Widget(weak))));
}

pub(crate) fn component_rc(name: &'static str, rc: std::rc::Weak<dyn std::any::Any>) {
    COMPONENTS.with(|c| c.borrow_mut().push((name, Held::Rc(rc))));
}

pub(super) fn components() -> std::collections::BTreeMap<&'static str, (usize, usize)> {
    let mut out = std::collections::BTreeMap::new();
    COMPONENTS.with(|c| {
        for (name, held) in c.borrow().iter() {
            let alive = match held {
                Held::Widget(w) => w.upgrade().is_some(),
                Held::Rc(w) => w.strong_count() > 0,
            };
            let e = out.entry(*name).or_insert((0, 0));
            e.0 += 1;
            e.1 += usize::from(alive);
        }
    });
    out
}

pub(super) fn constructed(win: &super::DrakeWindow) {
    LIVE.with(|l| l.set(l.get() + 1));
    EVER.with(|e| {
        e.borrow_mut()
            .push(glib::prelude::ObjectExt::downgrade(win));
    });
}

pub(super) fn disposed() {
    LIVE.with(|l| l.set(l.get().saturating_sub(1)));
}

pub(super) fn counts() -> (usize, usize, usize) {
    let live = LIVE.with(std::cell::Cell::get);
    let (ever, reachable) = EVER.with(|e| {
        let e = e.borrow();
        (e.len(), e.iter().filter(|w| w.upgrade().is_some()).count())
    });
    (live, ever, reachable)
}
