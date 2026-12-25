use serde_json::{Value as Json, json};
use zgx_desktop::WindowContext;
use zgx_script::{ScriptHost, Value};

use crate::auth::text;
use crate::engine;

const MAX_PACKS: u64 = 20;

pub fn install(_cx: &mut WindowContext, host: &ScriptHost) {
    host.async_action("cloud.status", |_| async { status(true).await });
    host.async_action("cloud.sessions", |_| async {
        let listed = call("CloudSessions", json!({})).await?;
        Ok(sessions_value(&listed))
    });
    host.async_action("cloud.wake", |args| {
        let thread = args.field("thread").map(text).filter(|c| !c.is_empty());
        let machine = args.field("machine").map(text).filter(|m| !m.is_empty());
        { let allowed = crate::plugins::preview::refuse("cloud.wake"); async move {
            allowed?;
            on_machine("CloudSessionWake", thread, machine).await
        } }
    });
    host.async_action("cloud.sleep", |args| {
        let thread = args.field("thread").map(text).filter(|c| !c.is_empty());
        { let allowed = crate::plugins::preview::refuse("cloud.sleep"); async move {
            allowed?;
            on_machine("CloudSessionSleep", thread, None).await
        } }
    });
    host.async_action("cloud.retry", |args| {
        let thread = args.field("thread").map(text).filter(|c| !c.is_empty());
        let machine = args.field("machine").map(text).filter(|m| !m.is_empty());
        { let allowed = crate::plugins::preview::refuse("cloud.retry"); async move {
            allowed?;
            on_machine("CloudSessionRetry", thread, machine).await
        } }
    });
    host.async_action("cloud.set_machine", |args| {
        let machine = args.field("machine").map(text).filter(|m| !m.is_empty());
        { let allowed = crate::plugins::preview::refuse("cloud.set_machine"); async move {
            allowed?;
            let status = call("CloudSetMachine", json!({ "machine": machine.ok_or("invalid")? })).await?;
            Ok(status_value(&status))
        } }
    });
    host.async_action("cloud.set_reach", |args| {
        let reach = args.field("reach").map(text).filter(|r| is_reach(r));
        { let allowed = crate::plugins::preview::refuse("cloud.set_reach"); async move {
            allowed?;
            let status = call("CloudSetReach", json!({ "reach": reach.ok_or("invalid")? })).await?;
            Ok(status_value(&status))
        } }
    });
    host.async_action("cloud.set_session_reach", |args| {
        let thread = args.field("thread").map(text).filter(|c| !c.is_empty());
        let reach = args.field("reach").map(text).filter(|r| is_reach(r));
        { let allowed = crate::plugins::preview::refuse("cloud.set_session_reach"); async move {
            allowed?;
            let params = json!({ "chatId": thread.ok_or("invalid")?, "reach": reach.ok_or("invalid")? });
            let session = call("CloudSessionSetReach", params).await?;
            Ok(session_value(&session))
        } }
    });
    host.async_action("cloud.move_chat", |args| {
        let chat = args.field("chat").or_else(|| args.field("chatId")).map(text).filter(|c| !c.is_empty());
        let target = args.field("target").map(text).filter(|t| !t.is_empty());
        let target_cwd = args.field("target_cwd").or_else(|| args.field("targetCwd")).map(text).filter(|c| !c.is_empty());
        let target_space_id = args.field("target_space_id").or_else(|| args.field("targetSpaceId")).map(text).filter(|s| !s.is_empty());
        let stop_active_turn = matches!(
            args.field("stop_active_turn").or_else(|| args.field("stopActiveTurn")),
            Some(Value::Bool(true))
        );
        let machine = args.field("machine").map(text).filter(|m| !m.is_empty());
        let reach = args.field("reach").map(text).filter(|r| is_reach(r));
        { let allowed = crate::plugins::preview::refuse("cloud.move_chat"); async move {
            allowed?;
            let mut params = json!({
                "chatId": chat.ok_or("invalid")?,
                "target": target.ok_or("invalid")?,
            });
            if let Some(cwd) = target_cwd {
                params["targetCwd"] = Json::from(cwd);
            }
            if let Some(space) = target_space_id {
                params["targetSpaceId"] = Json::from(space);
            }
            if stop_active_turn {
                params["stopActiveTurn"] = Json::from(true);
            }
            if let Some(machine) = machine {
                params["machine"] = Json::from(machine);
            }
            if let Some(reach) = reach {
                params["reach"] = Json::from(reach);
            }
            let result = call("MoveChatHost", params).await?;
            Ok(move_chat_value(&result))
        } }
    });
    host.async_action("cloud.keep_awake", |args| {
        let chat = args.field("chat").or_else(|| args.field("chatId")).map(text).filter(|c| !c.is_empty());
        let hours = args.field("hours").and_then(Value::as_f64).unwrap_or(4.0);
        { let allowed = crate::plugins::preview::refuse("cloud.keep_awake"); async move {
            allowed?;
            let params = json!({ "chatId": chat.ok_or("invalid")?, "hours": hours });
            let session = call("CloudKeepAwake", params).await?;
            Ok(session_value(&session))
        } }
    });
    host.async_action("cloud.run_setup_again", |args| {
        let chat = args.field("chat").or_else(|| args.field("chatId")).map(text).filter(|c| !c.is_empty());
        { let allowed = crate::plugins::preview::refuse("cloud.run_setup_again"); async move {
            allowed?;
            let params = json!({ "chatId": chat.ok_or("invalid")? });
            let result = call("CloudRunSetupAgain", params).await?;
            Ok(setup_run_value(&result))
        } }
    });
    host.async_action("cloud.read_hook_log", |args| {
        let chat = args.field("chat").or_else(|| args.field("chatId")).map(text).filter(|c| !c.is_empty());
        let hook = args.field("hook").map(text).filter(|h| is_hook(h));
        async move {
            let params = json!({ "chatId": chat.ok_or("invalid")?, "hook": hook.ok_or("invalid")? });
            let result = call("CloudReadHookLog", params).await?;
            Ok(hook_log_value(&result))
        }
    });
    host.async_action("cloud.snapshots", |_| async {
        let listed = call("CloudSnapshotStatus", json!({})).await?;
        Ok(snapshots_value(&listed))
    });
    host.async_action("cloud.rebuild_snapshot", |args| {
        let repo = args.field("repo").map(text).filter(|r| r.contains('/'));
        let base_branch = args.field("base_branch").or_else(|| args.field("baseBranch")).map(text).filter(|b| !b.is_empty());
        let force = match args.field("force") {
            Some(Value::Bool(b)) => Some(*b),
            _ => None,
        };
        { let allowed = crate::plugins::preview::refuse("cloud.rebuild_snapshot"); async move {
            allowed?;
            let mut params = json!({
                "repo": repo.ok_or("invalid")?,
                "baseBranch": base_branch.ok_or("invalid")?,
            });
            if let Some(force) = force {
                params["force"] = Json::from(force);
            }
            let result = call("CloudRebuildSnapshot", params).await?;
            Ok(snapshot_value(&result))
        } }
    });
    host.async_action("cloud.usage", |args| {
        let day = |key: &str| args.field(key).map(text).filter(|d| is_day(d));
        let range = day("from").zip(day("to"));
        async move {
            let (from, to) = range.ok_or("invalid")?;
            let usage = call("CloudUsage", json!({ "from": from, "to": to })).await?;
            Ok(usage_value(&usage))
        }
    });
    host.async_action("cloud.repos", |_| async {
        let listed = call("ListGithubRepos", json!({})).await?;
        Ok(repos_value(&listed))
    });
    host.async_action("cloud.branches", |args| {
        let repo = args.field("repo").map(text).filter(|r| r.contains('/'));
        let default = args.field("default").map(text).filter(|b| !b.is_empty());
        async move {
            let repo = repo.ok_or("invalid")?;
            let mut params = json!({ "repo": repo });
            if let Some(default) = &default {
                params["defaultBranch"] = Json::from(default.as_str());
            }
            let found = call("ListCloudBranches", params).await?;
            Ok(branches_value(&found, default.as_deref()))
        }
    });
    host.async_action("billing.status", |_| async {
        let status = call("BillingStatus", json!({})).await?;
        Ok(billing_value(&status))
    });
    host.async_action("billing.checkout", |args| {
        let kind = args.field("kind").map(text).unwrap_or_default();
        let params = match kind.as_str() {
            "subscription" => args
                .field("plan")
                .map(text)
                .filter(|p| !p.is_empty())
                .map(|plan| json!({ "kind": "subscription", "plan": plan })),
            "credits" => {
                let packs = args.field("packs").and_then(Value::as_f64).unwrap_or(1.0);
                let packs = (packs.max(1.0) as u64).min(MAX_PACKS);
                Some(json!({ "kind": "credits", "packs": packs }))
            }
            _ => None,
        };
        { let allowed = crate::plugins::preview::refuse("billing.checkout"); async move { allowed?; open_link("BillingCheckout", params.ok_or("invalid")?).await } }
    });
    host.async_action("billing.portal", |_| async { open_link("BillingPortal", json!({})).await });
}

async fn call(method: &str, params: Json) -> Result<Json, String> {
    engine::get().call(method, params).await.map_err(|error| {
        eprintln!("pacific-zgx: cloud: {method} failed: {error}");
        if error.to_ascii_lowercase().contains("unknown method") {
            "outdated".to_string()
        } else if error.contains("github_not_connected") {
            "github_not_connected".to_string()
        } else {
            engine::outcome(&error).to_string()
        }
    })
}

async fn status(set_up: bool) -> Result<Value, String> {
    let mut status = call("CloudStatus", json!({})).await?;
    if set_up && status["available"].as_bool() == Some(true) && status["state"].as_str() == Some("off") {
        eprintln!("pacific-zgx: cloud: setting up Cloud for the account");
        if let Ok(on) = call("CloudEnable", json!({})).await {
            status = on;
        }
    }
    Ok(status_value(&status))
}

async fn on_machine(method: &str, thread: Option<String>, machine: Option<String>) -> Result<Value, String> {
    let mut params = json!({ "chatId": thread.ok_or("invalid")? });
    if let Some(machine) = machine {
        params["machine"] = Json::from(machine);
    }
    let session = engine::get().call(method, params).await.map_err(|error| wake_failure(&error))?;
    Ok(session_value(&session))
}

fn wake_failure(error: &str) -> String {
    eprintln!("pacific-zgx: cloud: a machine's action failed: {error}");
    if error.contains("disk_too_small") {
        return "disk_too_small".into();
    }
    if error.to_ascii_lowercase().contains("unknown method") {
        return "outdated".into();
    }
    match engine::outcome(error) {
        "failed" => crate::sessions::cloud_words(error),
        word => word.to_string(),
    }
}

async fn open_link(method: &str, params: Json) -> Result<Value, String> {
    let link = call(method, params).await?;
    let url = link["url"].as_str().ok_or("failed")?;
    if !url.starts_with("https://") {
        return Err("failed".into());
    }
    crate::github::open_page(url);
    Ok(Value::Bool(true))
}

fn is_day(day: &str) -> bool {
    let b = day.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

fn num(v: &Json) -> Value {
    v.as_f64().map_or(Value::Nil, Value::from)
}

fn str_or_nil(v: &Json) -> Value {
    v.as_str().filter(|s| !s.is_empty()).map_or(Value::Nil, Value::from)
}

fn status_value(s: &Json) -> Value {
    Value::record([
        ("state", Value::from(s["state"].as_str().unwrap_or("off"))),
        ("available", Value::Bool(s["available"].as_bool() == Some(true))),
        ("device", str_or_nil(&s["deviceId"])),
        ("credits", num(&s["credits"])),
        ("error", str_or_nil(&s["error"])),
        ("failed_action", str_or_nil(&s["failedAction"])),
        ("awake", num(&s["awakeSessions"])),
        ("max_awake", num(&s["maxAwakeSessions"])),
        ("machines", machines_value(&s["machines"])),
        ("machine", str_or_nil(&s["machine"])),
        ("reach", str_or_nil(&s["reach"])),
    ])
}

fn is_reach(reach: &str) -> bool {
    matches!(reach, "devices" | "isolated")
}

fn is_hook(hook: &str) -> bool {
    matches!(hook, "setup" | "resume")
}

fn string_list_value(list: &Json) -> Value {
    let items: Vec<Value> = list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(Value::from))
        .collect();
    Value::List(items.into())
}

fn move_chat_value(r: &Json) -> Value {
    Value::record([
        ("chat_id", Value::from(r["chatId"].as_str().unwrap_or_default())),
        ("from_device_id", Value::from(r["fromDeviceId"].as_str().unwrap_or_default())),
        ("to_device_id", Value::from(r["toDeviceId"].as_str().unwrap_or_default())),
        ("host_epoch", Value::from(r["hostEpoch"].as_u64().unwrap_or(0) as f64)),
        ("cwd", str_or_nil(&r["cwd"])),
        ("branch", str_or_nil(&r["branch"])),
        ("unpushed_commits", Value::from(r["unpushedCommits"].as_u64().unwrap_or(0) as f64)),
        ("changed_files", Value::from(r["changedFiles"].as_u64().unwrap_or(0) as f64)),
        ("skipped_files", string_list_value(&r["skippedFiles"])),
        ("created_worktree", Value::Bool(r["createdWorktree"].as_bool() == Some(true))),
        ("native_session_transferred", Value::Bool(r["nativeSessionTransferred"].as_bool() == Some(true))),
    ])
}

fn setup_run_value(r: &Json) -> Value {
    let outcome = if r["outcome"].is_string() {
        &r["outcome"]
    } else {
        &r["status"]
    };
    Value::record([
        ("ok", r["ok"].as_bool().map_or(Value::Nil, Value::Bool)),
        ("outcome", str_or_nil(outcome)),
        ("exit_code", num(&r["exitCode"])),
        ("timed_out", r["timedOut"].as_bool().map_or(Value::Nil, Value::Bool)),
        ("log_path", str_or_nil(&r["logPath"])),
        ("duration_ms", num(&r["durationMs"])),
    ])
}

fn hook_log_value(r: &Json) -> Value {
    Value::record([
        ("hook", Value::from(r["hook"].as_str().unwrap_or_default())),
        ("path", Value::from(r["path"].as_str().unwrap_or_default())),
        ("content", Value::from(r["content"].as_str().unwrap_or_default())),
        ("exists", Value::Bool(r["exists"].as_bool() == Some(true))),
    ])
}

fn snapshot_value(s: &Json) -> Value {
    Value::record([
        ("repo", Value::from(s["repo"].as_str().unwrap_or_default())),
        ("base_branch", Value::from(s["baseBranch"].as_str().unwrap_or_default())),
        ("snapshot_name", Value::from(s["snapshotName"].as_str().unwrap_or_default())),
        ("baked_sha", str_or_nil(&s["bakedSha"])),
        ("setup_hash", str_or_nil(&s["setupHash"])),
        ("base_template", str_or_nil(&s["baseTemplate"])),
        ("status", Value::from(s["status"].as_str().unwrap_or_default())),
        ("built_at", s["builtAt"].as_f64().map_or(Value::Nil, |ms| Value::from(ms / 1000.0))),
        ("last_used_at", s["lastUsedAt"].as_f64().map_or(Value::Nil, |ms| Value::from(ms / 1000.0))),
        ("last_error", str_or_nil(&s["lastError"])),
        ("build_log_tail", str_or_nil(&s["buildLogTail"])),
    ])
}

fn snapshots_value(listed: &Json) -> Value {
    let snapshots: Vec<Value> = listed["snapshots"]
        .as_array()
        .into_iter()
        .flatten()
        .map(snapshot_value)
        .collect();
    Value::record([
        ("available", Value::Bool(listed["available"].as_bool() == Some(true))),
        ("snapshots", Value::List(snapshots.into())),
    ])
}

fn machines_value(list: &Json) -> Value {
    let machines: Vec<Value> = list
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["id"].is_string())
        .map(|m| {
            Value::record([
                ("id", Value::from(m["id"].as_str().unwrap_or_default())),
                ("name", str_or_nil(&m["name"])),
                ("vcpu", Value::from(m["vcpu"].as_f64().unwrap_or(0.0))),
                ("memory_gb", Value::from(m["memoryGB"].as_f64().unwrap_or(0.0))),
                ("disk_gb", Value::from(m["diskGiB"].as_f64().unwrap_or(0.0))),
                ("rate", Value::from(m["creditMultiplier"].as_f64().unwrap_or(1.0))),
            ])
        })
        .collect();
    Value::List(machines.into())
}

fn sessions_value(listed: &Json) -> Value {
    Value::List(listed["sessions"].as_array().into_iter().flatten().map(session_value).collect::<Vec<_>>().into())
}

fn session_value(s: &Json) -> Value {
    let disk = if s["disk"].is_object() {
        Value::record([
            ("used", Value::from(s["disk"]["usedGiB"].as_f64().unwrap_or(0.0))),
            ("capacity", Value::from(s["disk"]["capacityGiB"].as_f64().unwrap_or(0.0))),
            ("level", Value::from(s["disk"]["level"].as_str().unwrap_or("ok"))),
        ])
    } else {
        Value::Nil
    };
    let blocked = if s["wakeBlocked"].is_object() {
        Value::record([("reason", str_or_nil(&s["wakeBlocked"]["reason"])), ("needed", num(&s["wakeBlocked"]["neededGiB"]))])
    } else {
        Value::Nil
    };
    Value::record([
        ("thread", Value::from(s["chatId"].as_str().unwrap_or_default())),
        ("device", Value::from(s["deviceId"].as_str().unwrap_or_default())),
        ("state", Value::from(s["state"].as_str().unwrap_or("off"))),
        ("space", Value::from(s["spaceId"].as_str().unwrap_or_default())),
        ("repo", str_or_nil(&s["repo"])),
        ("error", str_or_nil(&s["error"])),
        ("failed_action", str_or_nil(&s["failedAction"])),
        ("machine", str_or_nil(&s["machine"])),
        ("reach", str_or_nil(&s["reach"])),
        ("stage", str_or_nil(&s["stage"])),
        ("disk", disk),
        ("wake_blocked", blocked),
        ("expires", s["expiresAt"].as_f64().map_or(Value::Nil, |ms| Value::from(ms / 1000.0))),
        ("restored", s["storeRecoveredAt"].as_f64().map_or(Value::Nil, |ms| Value::from(ms / 1000.0))),
        ("detached", Value::Bool(s["detached"].as_bool() == Some(true))),
        ("keep_awake_until", s["keepAwakeUntil"].as_f64().map_or(Value::Nil, |ms| Value::from(ms / 1000.0))),
        ("warm_until", s["warmUntil"].as_f64().map_or(Value::Nil, |ms| Value::from(ms / 1000.0))),
        ("disk_hydrating", Value::Bool(s["diskHydrating"].as_bool() == Some(true))),
        ("health_code", str_or_nil(&s["healthCode"])),
        ("snapshot_name", str_or_nil(&s["snapshotName"])),
        ("snapshot_sha", str_or_nil(&s["snapshotSha"])),
    ])
}

fn usage_value(u: &Json) -> Value {
    let days: Vec<Value> = u["days"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| {
            Some(Value::record([
                ("day", Value::from(d["day"].as_str()?)),
                ("credits", Value::from(d["credits"].as_f64().unwrap_or(0.0))),
            ]))
        })
        .collect();
    Value::record([
        ("days", Value::List(days.into())),
        ("credits", Value::from(u["credits"].as_f64().unwrap_or(0.0))),
        ("balance", Value::from(u["balance"].as_f64().unwrap_or(0.0))),
        ("available", Value::Bool(u["available"].as_bool() == Some(true))),
    ])
}

fn repos_value(listed: &Json) -> Value {
    let mut repos: Vec<&Json> = listed["repos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["fullName"].is_string())
        .collect();
    repos.sort_by(|a, b| {
        let pushed = |r: &Json| r["pushedAt"].as_i64().unwrap_or(0);
        let name = |r: &Json| r["fullName"].as_str().unwrap_or_default().to_ascii_lowercase();
        pushed(b).cmp(&pushed(a)).then_with(|| name(a).cmp(&name(b)))
    });
    Value::List(
        repos
            .into_iter()
            .map(|r| {
                Value::record([
                    ("name", Value::from(r["fullName"].as_str().unwrap_or_default())),
                    ("private", Value::Bool(r["private"].as_bool() == Some(true))),
                    ("branch", str_or_nil(&r["defaultBranch"])),
                    ("clone_url", str_or_nil(&r["cloneUrl"])),
                    ("pushed", Value::from(r["pushedAt"].as_f64().unwrap_or(0.0) / 1000.0)),
                    ("account", str_or_nil(&r["account"])),
                    ("accounts", accounts_value(&r["accounts"])),
                    ("installation", num(&r["installationId"])),
                ])
            })
            .collect::<Vec<_>>()
            .into(),
    )
}

fn accounts_value(accounts: &Json) -> Value {
    let Some(list) = accounts.as_array() else {
        return Value::Nil;
    };
    Value::List(list.iter().filter_map(|a| a.as_str().map(Value::from)).collect::<Vec<_>>().into())
}

fn branches_value(found: &Json, default: Option<&str>) -> Value {
    let mut names: Vec<&str> = found.as_array().into_iter().flatten().filter_map(|r| r["name"].as_str()).collect();
    if let Some(default) = default
        && let Some(at) = names.iter().position(|n| *n == default)
    {
        let d = names.remove(at);
        names.insert(0, d);
    }
    let first = names.first().copied();
    Value::List(
        names
            .into_iter()
            .map(|name| {
                let current = default.map_or(Some(name) == first, |d| d == name);
                Value::record([("name", Value::from(name)), ("current", Value::Bool(current))])
            })
            .collect::<Vec<_>>()
            .into(),
    )
}

fn plan_value(p: &Json) -> Value {
    Value::record([
        ("id", Value::from(p["id"].as_str().unwrap_or_default())),
        ("name", Value::from(p["name"].as_str().unwrap_or_default())),
        ("price_cents", Value::from(p["priceCents"].as_f64().unwrap_or(0.0))),
        ("monthly_credits", Value::from(p["monthlyCredits"].as_f64().unwrap_or(0.0))),
    ])
}

fn billing_value(b: &Json) -> Value {
    let credits = &b["credits"];
    let secs = |v: &Json| v.as_f64().map_or(Value::Nil, |ms| Value::from(ms / 1000.0));
    let plan = if b["plan"].is_object() {
        let p = &b["plan"];
        Value::record([
            ("id", Value::from(p["id"].as_str().unwrap_or_default())),
            ("name", Value::from(p["name"].as_str().unwrap_or_default())),
            ("price_cents", Value::from(p["priceCents"].as_f64().unwrap_or(0.0))),
            ("monthly_credits", Value::from(p["monthlyCredits"].as_f64().unwrap_or(0.0))),
            ("status", Value::from(p["status"].as_str().unwrap_or("active"))),
            ("period_end", secs(&p["periodEnd"])),
            ("cancel_at_period_end", Value::Bool(p["cancelAtPeriodEnd"].as_bool() == Some(true))),
        ])
    } else {
        Value::Nil
    };
    let plans: Vec<Value> = b["plans"].as_array().into_iter().flatten().map(plan_value).collect();
    Value::record([
        ("available", Value::Bool(b["available"].as_bool() == Some(true))),
        ("plan", plan),
        (
            "credits",
            Value::record([
                ("monthly", Value::from(credits["monthly"].as_f64().unwrap_or(0.0))),
                ("monthly_total", Value::from(credits["monthlyTotal"].as_f64().unwrap_or(0.0))),
                ("monthly_ends", secs(&credits["monthlyEndsAt"])),
                ("extra", Value::from(credits["extra"].as_f64().unwrap_or(0.0))),
                ("total", Value::from(credits["total"].as_f64().unwrap_or(0.0))),
            ]),
        ),
        ("plans", Value::List(plans.into())),
        (
            "pack",
            Value::record([
                ("price_cents", Value::from(b["pack"]["priceCents"].as_f64().unwrap_or(0.0))),
                ("credits", Value::from(b["pack"]["credits"].as_f64().unwrap_or(0.0))),
            ]),
        ),
        ("has_customer", Value::Bool(b["hasCustomer"].as_bool() == Some(true))),
        ("unlimited", Value::Bool(b["unlimited"].as_bool() == Some(true))),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machines_and_a_session_read_as_the_scripts_expect() {
        let status = json!({ "state": "ready", "available": true, "deviceId": "cloud-1", "machine": "large", "reach": "isolated",
            "machines": [{ "id": "xlarge", "name": "Extra large", "vcpu": 8, "memoryGB": 32, "diskGiB": 400, "creditMultiplier": 5.56 }] });
        let out: Json = serde_json::from_str(&status_value(&status).to_json()).unwrap();
        assert_eq!(out["machine"], "large");
        assert_eq!(out["reach"], "isolated");
        assert_eq!(out["machines"][0]["disk_gb"], 400.0);
        assert_eq!(out["machines"][0]["memory_gb"], 32.0);
        assert_eq!(out["machines"][0]["rate"], 5.56);

        let session = json!({ "chatId": "c1", "deviceId": "cloud-s1", "state": "sleeping", "repo": "acme/atlas", "machine": "default", "reach": "devices",
            "disk": { "usedGiB": 41.5, "capacityGiB": 50, "level": "warn" },
            "wakeBlocked": { "reason": "disk_too_small", "neededGiB": 150 },
            "expiresAt": 1_800_000_000_000_i64, "storeRecoveredAt": 1_799_000_000_000_i64 });
        let out: Json = serde_json::from_str(&session_value(&session).to_json()).unwrap();
        assert_eq!(out["thread"], "c1");
        assert_eq!(out["reach"], "devices");
        assert_eq!(out["disk"]["used"], 41.5);
        assert_eq!(out["disk"]["level"], "warn");
        assert_eq!(out["wake_blocked"]["needed"], 150.0);
        assert_eq!(out["expires"], 1_800_000_000.0);
        assert_eq!(out["restored"], 1_799_000_000.0);
    }

    #[test]
    fn an_old_edge_s_answers_read_with_nothing_of_the_new_fields() {
        let out: Json = serde_json::from_str(&status_value(&json!({ "state": "ready", "available": true })).to_json()).unwrap();
        assert_eq!(out["machines"].as_array().map(Vec::len), Some(0));
        assert!(out["machine"].is_null());
        assert!(out["reach"].is_null());
        let out: Json = serde_json::from_str(&session_value(&json!({ "chatId": "c", "deviceId": "d", "state": "ready" })).to_json()).unwrap();
        assert!(out["disk"].is_null());
        assert!(out["wake_blocked"].is_null());
        assert!(out["expires"].is_null());
        assert!(out["restored"].is_null());
        assert!(out["machine"].is_null());
        assert!(out["reach"].is_null());
    }

    #[test]
    fn only_the_two_reaches_are_asked_for() {
        assert!(is_reach("devices"));
        assert!(is_reach("isolated"));
        assert!(!is_reach("everything"));
        assert!(!is_reach(""));
    }

    #[test]
    fn only_setup_and_resume_hook_logs_are_asked_for() {
        assert!(is_hook("setup"));
        assert!(is_hook("resume"));
        assert!(!is_hook("other"));
        assert!(!is_hook(""));
    }

    #[test]
    fn session_v2_fields_and_action_values_serialize_cleanly() {
        let session = json!({
            "chatId": "c2",
            "deviceId": "cloud-s2",
            "state": "sleeping",
            "detached": true,
            "keepAwakeUntil": 1_800_014_400_000_i64,
            "warmUntil": 1_800_000_600_000_i64,
            "diskHydrating": true,
            "healthCode": "host_disk_full",
            "snapshotName": "pproj-abc123",
            "snapshotSha": "deadbeef1234",
        });
        let out: Json = serde_json::from_str(&session_value(&session).to_json()).unwrap();
        assert_eq!(out["detached"], true);
        assert_eq!(out["keep_awake_until"], 1_800_014_400.0);
        assert_eq!(out["warm_until"], 1_800_000_600.0);
        assert_eq!(out["disk_hydrating"], true);
        assert_eq!(out["health_code"], "host_disk_full");
        assert_eq!(out["snapshot_name"], "pproj-abc123");
        assert_eq!(out["snapshot_sha"], "deadbeef1234");

        let moved = json!({
            "chatId": "c2",
            "fromDeviceId": "cloud-s2",
            "toDeviceId": "mac-1",
            "hostEpoch": 3,
            "cwd": "/tmp/wt",
            "branch": "feat/x",
            "unpushedCommits": 2,
            "changedFiles": 3,
            "skippedFiles": ["big.bin"],
            "createdWorktree": true,
            "nativeSessionTransferred": true,
        });
        let out: Json = serde_json::from_str(&move_chat_value(&moved).to_json()).unwrap();
        assert_eq!(out["chat_id"], "c2");
        assert_eq!(out["host_epoch"], 3.0);
        assert_eq!(out["unpushed_commits"], 2.0);
        assert_eq!(out["changed_files"], 3.0);
        assert_eq!(out["skipped_files"], json!(["big.bin"]));
        assert_eq!(out["created_worktree"], true);
        assert_eq!(out["native_session_transferred"], true);

        let snap = json!({
            "available": true,
            "snapshots": [{
                "repo": "acme/atlas",
                "baseBranch": "main",
                "snapshotName": "pproj-1",
                "bakedSha": "abcdef123456",
                "status": "ready",
                "builtAt": 1_800_000_000_000_i64,
            }],
        });
        let out: Json = serde_json::from_str(&snapshots_value(&snap).to_json()).unwrap();
        assert_eq!(out["available"], true);
        assert_eq!(out["snapshots"][0]["repo"], "acme/atlas");
        assert_eq!(out["snapshots"][0]["base_branch"], "main");
        assert_eq!(out["snapshots"][0]["built_at"], 1_800_000_000.0);
    }

    #[test]
    fn setup_run_value_reads_engine_outcome_and_legacy_status() {
        let ok = json!({
            "ok": true,
            "outcome": "succeeded",
            "logPath": "/home/user/.pacific/logs/setup.log",
            "durationMs": 1420,
        });
        let out: Json = serde_json::from_str(&setup_run_value(&ok).to_json()).unwrap();
        assert_eq!(out["ok"], true);
        assert_eq!(out["outcome"], "succeeded");
        assert_eq!(out["log_path"], "/home/user/.pacific/logs/setup.log");
        assert_eq!(out["duration_ms"], 1420.0);
        assert!(out["exit_code"].is_null());
        assert!(out["timed_out"].is_null());

        let failed = json!({
            "ok": false,
            "outcome": "failed",
            "exitCode": 127,
            "timedOut": true,
            "logPath": "/home/user/.pacific/logs/setup.log",
            "durationMs": 300000,
        });
        let out: Json = serde_json::from_str(&setup_run_value(&failed).to_json()).unwrap();
        assert_eq!(out["ok"], false);
        assert_eq!(out["outcome"], "failed");
        assert_eq!(out["exit_code"], 127.0);
        assert_eq!(out["timed_out"], true);
        assert_eq!(out["duration_ms"], 300000.0);

        let legacy = json!({
            "status": "ok",
            "exitCode": 0,
            "logPath": "~/.pacific/logs/setup.log",
        });
        let out: Json = serde_json::from_str(&setup_run_value(&legacy).to_json()).unwrap();
        assert!(out["ok"].is_null());
        assert_eq!(out["outcome"], "ok");
        assert_eq!(out["exit_code"], 0.0);
    }

    #[test]
    fn a_refused_wake_says_why() {
        assert_eq!(wake_failure("disk_too_small: That machine holds 20 GB."), "disk_too_small");
        assert_eq!(wake_failure("unknown method CloudSessionWake"), "outdated");
        assert_eq!(wake_failure("All 5 of your Cloud sessions that may run at once are busy."), "All 5 of your Cloud sessions that may run at once are busy.");
    }

    #[test]
    fn days_are_checked() {
        assert!(is_day("2026-11-01"));
        assert!(!is_day("2026-11-1"));
        assert!(!is_day("2026/11/01"));
        assert!(!is_day("x026-11-01"));
    }

    #[test]
    fn branches_put_the_default_first() {
        let found = json!([{ "name": "dev" }, { "name": "main" }, { "name": "fix" }]);
        let listed = branches_value(&found, Some("main")).to_json();
        let listed: Json = serde_json::from_str(&listed).unwrap();
        assert_eq!(listed[0]["name"], "main");
        assert_eq!(listed[0]["current"], true);
        assert_eq!(listed[1]["current"], false);
        let none = branches_value(&json!([{ "name": "a" }, { "name": "b" }]), None).to_json();
        let none: Json = serde_json::from_str(&none).unwrap();
        assert_eq!(none[0]["current"], true);
    }

    #[test]
    fn repos_sort_newest_first() {
        let listed = json!({ "repos": [
            { "fullName": "a/old", "pushedAt": 1000, "private": false },
            { "fullName": "a/new", "pushedAt": 5000, "private": true, "defaultBranch": "main" },
        ] });
        let out: Json = serde_json::from_str(&repos_value(&listed).to_json()).unwrap();
        assert_eq!(out[0]["name"], "a/new");
        assert_eq!(out[0]["private"], true);
        assert_eq!(out[0]["branch"], "main");
        assert_eq!(out[0]["pushed"], 5.0);
    }

    #[test]
    fn repos_name_who_reaches_them_when_the_vault_says() {
        let listed = json!({ "repos": [
            { "fullName": "a/both", "pushedAt": 2000, "account": "work-me",
              "accounts": ["work-me", "home-me"], "installationId": 100 },
            { "fullName": "a/old", "pushedAt": 1000 },
        ] });
        let out: Json = serde_json::from_str(&repos_value(&listed).to_json()).unwrap();
        assert_eq!(out[0]["account"], "work-me");
        assert_eq!(out[0]["accounts"], json!(["work-me", "home-me"]));
        assert_eq!(out[0]["installation"], 100.0);
        assert!(out[1]["account"].is_null());
        assert!(out[1]["accounts"].is_null());
        assert!(out[1]["installation"].is_null());
    }

    #[test]
    fn cloud_machine_luau_tests_pass() {
        let ui = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui");
        let report = zgx_script::test_runner::run(&ui, Some("Cloud machine:"), |outcome| {
            if let Some(failure) = &outcome.failure {
                eprintln!("{}: {failure}", outcome.name);
            }
        })
        .expect("luau tests load");
        assert!(report.outcomes.len() >= 1, "no tests matched Cloud machine:");
        assert_eq!(report.failed(), 0, "{report:?}");
    }
}
