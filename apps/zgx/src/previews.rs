use serde_json::{Value as Json, json};
use std::{cell::RefCell, rc::Rc};
use zgx_script::{ScriptHost, Shared, Value};
use pacific_preview_label::{process_label, shown_command};

use crate::engine::{
    self,
    rpc::{Rpc, Watch},
};

#[derive(Default)]
struct Previews {
    shared: RefCell<Vec<Shared>>,
    thread: RefCell<Option<String>>,
    watch: RefCell<Option<Watch>>,
    listening: std::cell::Cell<bool>,
}

thread_local! {
    static PREVIEWS: Rc<Previews> = Rc::new(Previews::default());
}

pub fn install(host: &ScriptHost) {
    let p = PREVIEWS.with(Rc::clone);
    p.shared.borrow_mut().push(host.shared("previews", Value::Nil));
    if !p.listening.replace(true) {
        let weak = Rc::downgrade(&p);
        engine::get().on_connect(move |rpc| {
            let Some(p) = weak.upgrade() else { return };
            let thread = p.thread.borrow().clone();
            if let Some(thread) = thread {
                p.start(rpc, thread);
            }
        });
    }
    let me = p.clone();
    host.action("previews.watch", move |arg| {
        let thread = arg.field("chatId").map(crate::auth::text).unwrap_or_default();
        if thread.is_empty() {
            return;
        }
        if me.thread.borrow().as_deref() == Some(thread.as_str()) && me.watch.borrow().is_some() {
            return;
        }
        *me.thread.borrow_mut() = Some(thread.clone());
        match engine::get().current() {
            Some(rpc) => me.start(&rpc, thread),
            None => me.publish(waiting(&thread)),
        }
    });
    let me = p.clone();
    host.action("previews.unwatch", move |_| {
        *me.thread.borrow_mut() = None;
        *me.watch.borrow_mut() = None;
        me.publish(Value::Nil);
    });
}

impl Previews {
    fn start(&self, rpc: &Rpc, thread: String) {
        self.publish(waiting(&thread));
        let weak = PREVIEWS.with(Rc::downgrade);
        let watched = thread.clone();
        let watch = rpc.watch("WatchPreviews", json!({ "chatId": thread }), move |item| {
            if let Some(p) = weak.upgrade() {
                if p.thread.borrow().as_deref() == Some(watched.as_str()) {
                    p.publish(snapshot(&watched, &item));
                }
            }
        });
        *self.watch.borrow_mut() = Some(watch);
    }

    fn publish(&self, value: Value) {
        for shared in self.shared.borrow().iter() {
            shared.set(value.clone());
        }
    }
}

fn waiting(thread: &str) -> Value {
    Value::record([
        ("thread", Value::from(thread)),
        ("ready", Value::Bool(false)),
        ("services", Value::List(Vec::<Value>::new().into())),
    ])
}

fn preferred_preview_url(public_url: Option<&str>, hostname: &str, proxy_port: u64, port: u64) -> String {
    if let Some(url) = public_url
        .map(str::trim)
        .filter(|u| u.starts_with("https://") && u.len() <= 1024)
    {
        return url.to_string();
    }
    if proxy_port > 0 && !hostname.is_empty() {
        format!("http://{hostname}:{proxy_port}")
    } else {
        format!("http://localhost:{port}")
    }
}

fn snapshot(thread: &str, item: &Json) -> Value {
    let proxy_port = item["proxyPort"].as_u64().unwrap_or(0);
    let services: Vec<Value> = item["services"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let hostname = s["hostname"].as_str().unwrap_or_default();
            let port = s["port"].as_u64().unwrap_or(0);
            let public_url = s["publicUrl"]
                .as_str()
                .map(str::trim)
                .filter(|u| u.starts_with("https://") && u.len() <= 1024);
            let url = preferred_preview_url(public_url, hostname, proxy_port, port);
            let pid = s["pid"].as_u64().unwrap_or(0);
            let cwd = s["cwd"].as_str().unwrap_or_default();
            let args = local_args(pid as u32, cwd);
            let process = match s["process"].as_str() {
                Some(named) if !named.is_empty() => named.to_string(),
                _ => process_label(&args),
            };
            Value::record([
                ("id", Value::from(s["id"].as_str().unwrap_or_default())),
                ("name", Value::from(s["name"].as_str().unwrap_or_default())),
                ("port", Value::Num(port as f64)),
                ("url", Value::from(url.as_str())),
                (
                    "public_url",
                    public_url.map_or(Value::Nil, Value::from),
                ),
                (
                    "project",
                    Value::from(s["projectName"].as_str().unwrap_or_default()),
                ),
                (
                    "device",
                    Value::from(s["deviceName"].as_str().unwrap_or_default()),
                ),
                ("cwd", Value::from(cwd)),
                ("pid", Value::Num(pid as f64)),
                (
                    "started",
                    Value::Num(s["startedAt"].as_u64().unwrap_or(0) as f64),
                ),
                ("process", Value::from(process.as_str())),
                ("command", Value::from(command_line(&shown_command(&args)).as_str())),
            ])
        })
        .collect();
    let mut fields = vec![
        ("thread", Value::from(thread)),
        ("ready", Value::Bool(true)),
        (
            "remote",
            Value::Bool(item["remote"].as_bool().unwrap_or(false)),
        ),
        ("services", Value::List(services.into())),
    ];
    if let Some(error) = item["error"].as_str() {
        fields.push(("error", Value::from(error)));
    }
    if let Some(project) = item["projectName"].as_str() {
        fields.push(("project", Value::from(project)));
    }
    Value::record(fields)
}

#[cfg(target_os = "linux")]
fn local_args(pid: u32, cwd: &str) -> Vec<String> {
    if pid == 0 || cwd.is_empty() {
        return Vec::new();
    }
    let here = std::fs::read_link(format!("/proc/{pid}/cwd")).ok();
    if here.as_deref() != Some(std::path::Path::new(cwd)) {
        return Vec::new();
    }
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .unwrap_or_default()
        .split(|b| *b == 0)
        .filter(|b| !b.is_empty())
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .collect()
}

#[cfg(not(target_os = "linux"))]
fn local_args(_pid: u32, _cwd: &str) -> Vec<String> {
    Vec::new()
}

fn command_line(args: &[String]) -> String {
    let line = args
        .iter()
        .map(|a| {
            if a.contains(' ') {
                format!("\"{a}\"")
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    clip(&line, 600)
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snapshot_names_each_service_through_the_proxy() {
        let item = json!({
            "proxyPort": 27800,
            "services": [{ "id": "a", "name": "web", "port": 3000, "hostname": "web.pacific.localhost", "projectName": "site", "deviceName": "mac", "cwd": "/w" }],
            "remote": false
        });
        let v = snapshot("c1", &item);
        let Value::List(list) = v.field("services").unwrap() else { panic!("services") };
        assert_eq!(list.len(), 1);
        assert_eq!(crate::auth::text(&list[0].field("url").unwrap()), "http://web.pacific.localhost:27800");
        assert!(matches!(list[0].field("public_url"), Some(Value::Nil)));
        assert!(v.field("ready").unwrap().truthy());
        assert_eq!(crate::auth::text(&list[0].field("process").unwrap()), "");
    }

    #[test]
    fn a_cloud_preview_prefers_its_boat_https_public_url() {
        let item = json!({
            "proxyPort": 27800,
            "services": [
                {
                    "id": "cloud-web",
                    "name": "vite",
                    "port": 5173,
                    "hostname": "vite.pacific.localhost",
                    "publicUrl": "https://abc-5173.on.boat.dev?_token=tok",
                    "projectName": "site",
                    "deviceName": "cloud-s1",
                    "cwd": "/home/user/site"
                },
                {
                    "id": "local-web",
                    "name": "api",
                    "port": 3000,
                    "hostname": "api.pacific.localhost",
                    "projectName": "site",
                    "deviceName": "mac",
                    "cwd": "/w"
                },
                {
                    "id": "bad-public",
                    "name": "unsafe",
                    "port": 4000,
                    "hostname": "unsafe.pacific.localhost",
                    "publicUrl": "javascript:alert(1)",
                    "projectName": "site",
                    "deviceName": "cloud-s1",
                    "cwd": "/home/user/site"
                }
            ],
            "remote": true
        });
        let v = snapshot("c1", &item);
        let Value::List(list) = v.field("services").unwrap() else { panic!("services") };
        assert_eq!(list.len(), 3);
        assert_eq!(
            crate::auth::text(&list[0].field("url").unwrap()),
            "https://abc-5173.on.boat.dev?_token=tok"
        );
        assert_eq!(
            crate::auth::text(&list[0].field("public_url").unwrap()),
            "https://abc-5173.on.boat.dev?_token=tok"
        );
        assert_eq!(
            crate::auth::text(&list[1].field("url").unwrap()),
            "http://api.pacific.localhost:27800"
        );
        assert!(matches!(list[1].field("public_url"), Some(Value::Nil)));
        assert_eq!(
            crate::auth::text(&list[2].field("url").unwrap()),
            "http://unsafe.pacific.localhost:27800"
        );
        assert!(matches!(list[2].field("public_url"), Some(Value::Nil)));
    }

    #[test]
    fn a_service_is_named_as_the_engine_names_it() {
        let item = json!({
            "proxyPort": 27800,
            "services": [{ "id": "a", "name": "HTTP server", "port": 8000, "hostname": "h.localhost", "pid": 9, "startedAt": 5,
                "cwd": "/nowhere", "process": "python3 -m http.server" }],
        });
        let v = snapshot("c1", &item);
        let Value::List(list) = v.field("services").unwrap() else {
            panic!("services")
        };
        assert_eq!(
            crate::auth::text(&list[0].field("process").unwrap()),
            "python3 -m http.server"
        );
        assert_eq!(crate::auth::text(&list[0].field("command").unwrap()), "");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_service_on_this_machine_is_named_from_its_process() {
        let pid = std::process::id();
        let cwd = std::env::current_dir().unwrap();
        let item = json!({
            "services": [{ "id": "a", "name": "HTTP server", "port": 1, "hostname": "h.localhost", "pid": pid, "cwd": cwd.to_string_lossy() }],
        });
        let v = snapshot("c1", &item);
        let Value::List(list) = v.field("services").unwrap() else {
            panic!("services")
        };
        assert!(!crate::auth::text(&list[0].field("process").unwrap()).is_empty());
        let item = json!({ "services": [{ "id": "a", "pid": pid, "cwd": "/nowhere" }] });
        let v = snapshot("c1", &item);
        let Value::List(list) = v.field("services").unwrap() else {
            panic!("services")
        };
        assert_eq!(crate::auth::text(&list[0].field("process").unwrap()), "");
    }

    #[test]
    fn a_process_is_named_in_a_few_words() {
        let label =
            |a: &[&str]| process_label(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            label(&[
                "/w/target/debug/deps/pacific_engine-0123456789abcdef",
                "--test-threads",
                "4"
            ]),
            "cargo test pacific_engine"
        );
        assert_eq!(label(&["/usr/bin/pacific-engine", "serve"]), "pacific-engine");
        assert_eq!(label(&["node", "/w/server.js"]), "node server.js");
        assert_eq!(
            label(&["node", "/w/node_modules/.bin/vite", "--port", "5173"]),
            "vite"
        );
        assert_eq!(
            label(&["node", "/w/node_modules/@scope/cli/bin/run.js"]),
            "@scope/cli"
        );
        assert_eq!(
            label(&["/usr/bin/python3", "-m", "http.server", "8000"]),
            "python3 -m http.server"
        );
        assert_eq!(label(&["python", "app.py"]), "python app.py");
        assert_eq!(label(&["npm", "run", "dev"]), "npm run dev");
        assert_eq!(label(&["cargo", "test", "-p", "x"]), "cargo test");
        assert_eq!(label(&["npx", "--token", "abc", "server"]), "npx server");
        assert_eq!(label(&["node", "--api-key", "s3cr3t", "app.js"]), "node app.js");
        assert_eq!(label(&[]), "");
    }

}
