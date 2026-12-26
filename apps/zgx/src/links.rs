use std::cell::{Cell, RefCell};

use zgx_script::{ScriptHost, Shared, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Thread(String),
    Drive(String),
    Settings(&'static str),
}

pub fn parse(url: &str) -> Option<(Target, Option<String>)> {
    // Drive links carry an opaque id, never a path or account credentials.
    // Resolution always goes through the current user's authenticated Drive.
    if let Some(id) = url.strip_prefix("pacific://open/drive/") {
        if !(1..=128).contains(&id.len())
            || !id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return None;
        }
        return Some((Target::Drive(id.to_owned()), None));
    }
    if let Some(target) = pacific_notify::link_target(url) {
        return Some(if target == pacific_notify::AGENT_UPDATES_TARGET {
            (Target::Settings("providers"), None)
        } else {
            (Target::Thread(target.to_owned()), None)
        });
    }
    let link = pacific_notify::links::parse_conversation_link(url).ok()?;
    Some((Target::Thread(link.thread_id), Some(link.workspace)))
}

thread_local! {
    static WINDOWS: RefCell<Vec<Shared>> = const { RefCell::new(Vec::new()) };
    static SEQ: Cell<u64> = const { Cell::new(0) };
    static LAST: RefCell<Value> = RefCell::new(Value::record([("seq", Value::from(0.0))]));
}

pub fn install(host: &ScriptHost) {
    let last = LAST.with(|l| l.borrow().clone());
    WINDOWS.with(|w| w.borrow_mut().push(host.shared("app.link", last)));
}

pub fn open(url: &str) {
    let Some((target, workspace)) = parse(url) else {
        eprintln!("pacific-zgx: links: not a Pacific link: {url}");
        return;
    };
    let Some(workspace) = workspace else {
        tell(target);
        return;
    };
    crate::engine::get().spawn(async move {
        match crate::sessions::current_locator().await {
            Some(current) if current == workspace => tell(target),
            Some(_) => eprintln!("pacific-zgx: links: this conversation link belongs to another workspace"),
            None => eprintln!("pacific-zgx: links: the workspace isn't known yet; the link wasn't opened"),
        }
    });
}

pub fn take_banner_clicks() {
    pacific_notify::on_click(|target| {
        activate();
        clicked(&target);
    });
}

fn clicked(target: &str) {
    open(&pacific_notify::link(target));
}

#[cfg(target_os = "macos")]
fn activate() {
    use objc::{class, msg_send, sel, sel_impl};
    unsafe {
        let app: *mut objc::runtime::Object = msg_send![class!(NSApplication), sharedApplication];
        if !app.is_null() {
            let _: () = msg_send![app, activateIgnoringOtherApps: true];
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn activate() {}

fn tell(target: Target) {
    let seq = SEQ.with(|s| {
        s.set(s.get() + 1);
        s.get()
    });
    let mut fields = vec![("seq", Value::from(seq as f64))];
    match target {
        Target::Thread(id) => fields.push(("thread", Value::from(id.as_str()))),
        Target::Drive(id) => fields.push(("drive", Value::from(id.as_str()))),
        Target::Settings(page) => fields.push(("settings", Value::from(page))),
    }
    let value = Value::record(fields);
    LAST.with(|l| *l.borrow_mut() = value.clone());
    WINDOWS.with(|w| {
        for shared in w.borrow().iter() {
            shared.set(value.clone());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn last() -> (Option<String>, Option<String>) {
        LAST.with(|l| {
            let l = l.borrow();
            let text = |k: &str| match l.field(k) {
                Some(Value::Str(s)) => Some(s.to_string()),
                Some(Value::Text(s)) => Some(s.to_string()),
                _ => None,
            };
            (text("thread"), text("settings"))
        })
    }

    #[test]
    fn drive_links_resolve_only_opaque_ids() {
        assert_eq!(parse("pacific://open/drive/file-123_abc"), Some((Target::Drive("file-123_abc".into()), None)));
        for id in ["", "/etc/passwd", "../secret", "file?path=a", "folder%2ffile", "#"] {
            assert!(parse(&format!("pacific://open/drive/{id}")).is_none());
        }
    }

    #[test]
    fn a_clicked_banner_opens_its_thread() {
        clicked("thread-42");
        assert_eq!(last(), (Some("thread-42".into()), None));
        clicked(pacific_notify::AGENT_UPDATES_TARGET);
        assert_eq!(last(), (None, Some("providers".into())));
    }

    #[test]
    fn banners_and_thread_links_open_where_pacific_s_do() {
        assert_eq!(parse(&pacific_notify::link("thread-1")), Some((Target::Thread("thread-1".into()), None)));
        assert_eq!(
            parse(&pacific_notify::link(pacific_notify::AGENT_UPDATES_TARGET)),
            Some((Target::Settings("providers"), None))
        );
        let link = pacific_notify::links::conversation_link("c 1", "abc");
        assert_eq!(parse(&link), Some((Target::Thread("c 1".into()), Some("abc".into()))));
        assert_eq!(parse("https://example.com"), None);
        assert_eq!(parse("pacific://open/chat/id"), None);
    }
}
