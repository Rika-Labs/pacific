//! How well plain-language searches find a thread, and whether `extract` shows the decision
//! that currently stands. Wording is varied on purpose: these are the ways people write.

use chrono::{Duration, Utc};
use pacific_doc::{MessagePart, MessageRole, MessageStatus, SessionMessageEntry};
use pacific_engine::search_index::SearchIndex;
use pacific_engine::thread_reader::extract_structured_evidence;
use pacific_proto::Thread;

fn entry(id: String, role: MessageRole, text: &str, at: i64) -> SessionMessageEntry {
    SessionMessageEntry {
        id: id.clone(),
        role,
        parts: vec![MessagePart::Text { id: format!("t-{id}"), text: text.to_owned() }],
        created_at: at,
        device_id: "dev".into(),
        status: Some(MessageStatus::Complete),
        continuation_of: None,
        duration_ms: None,
        reactions: Vec::new(),
    }
}

/// (title, first message, last message)
const THREADS: &[(&str, &str, &str)] = &[
    ("Session refresh bug", "People are signed out after an hour.", "The refresh token expired before the access token. Fixed the TTL in auth/session.rs."),
    ("Login page polish", "Align the login form and fix the focus ring.", "Login page spacing matches the design now."),
    ("OAuth for GitHub", "Add GitHub as an OAuth provider.", "GitHub sign-in works; the callback stores the access token."),
    ("Upload retries", "Large uploads fail on hotel wifi.", "Uploads now resume from the last acknowledged chunk and retry with backoff."),
    ("Image thumbnails", "Generate thumbnails for uploaded images.", "Thumbnails are made in a worker with libvips."),
    ("Postgres upgrade", "Move the database from Postgres 14 to 16.", "Upgraded with pg_upgrade; replication slots had to be recreated."),
    ("Slow orders query", "The orders list takes eight seconds.", "Added a composite index on customer_id and created_at; it takes 40 ms."),
    ("Nightly backup job", "Backups have not run since Friday.", "Cron used the wrong timezone. The backup runs at 02:00 UTC."),
    ("Invoice PDF export", "Customers want invoices as PDF.", "PDF export renders with headless Chrome and matches the web invoice."),
    ("Currency rounding", "Totals are off by a cent in yen and dinar.", "Rounding now uses the minor unit of each currency."),
    ("Stripe webhooks", "Duplicate charges appear after webhook retries.", "Webhook handler is idempotent on the event id."),
    ("Dark mode", "Add a dark theme.", "Dark theme follows the system setting, with a manual switch."),
    ("Sidebar resize", "Let people drag the sidebar wider.", "Sidebar width is draggable and remembered per window."),
    ("Keyboard shortcuts", "Add shortcuts for switching tabs.", "Command-1 to Command-9 switch tabs."),
    ("Crash on startup", "The app crashes on launch on Intel Macs.", "The crash was an unaligned read in the config loader."),
    ("Memory leak in terminal", "The app reaches 4 GB after a day.", "Terminal scrollback was never freed when a tab closed."),
    ("CI is flaky", "Half the pull requests need a rerun.", "The websocket test raced its own server; it waits for the bind now."),
    ("Speed up CI", "Builds take 25 minutes.", "Caching the cargo registry and splitting tests cut CI to 9 minutes."),
    ("Release notarization", "Apple rejects the build.", "Notarization needed the hardened runtime on the helper binary."),
    ("Auto update", "Ship updates without a reinstall.", "The updater swaps the bundle on quit and rolls back if it fails to start."),
    ("Email deliverability", "Password reset mail lands in spam.", "Added DKIM and DMARC records and moved to a dedicated domain."),
    ("Push notifications", "Send a push when a build finishes.", "Push works on iOS and Android with collapsed duplicates."),
    ("Search relevance", "Product search returns odd results.", "Boosted title matches and dropped stemming for part numbers."),
    ("Rate limiting", "One customer is hammering the API.", "Token bucket per API key, 100 requests a second, answers 429."),
    ("GraphQL migration", "Should the public API move to GraphQL?", "Decided to stay on REST; GraphQL caching was too costly."),
    ("Kubernetes costs", "The cluster bill doubled.", "Right-sized the node pool and moved batch work to spot instances."),
    ("Log retention", "Logs fill the disk.", "Logs rotate daily and are kept for 14 days."),
    ("Tracing", "We cannot see where requests spend time.", "OpenTelemetry spans cover the gateway and the workers."),
    ("Accessibility audit", "VoiceOver skips the toolbar.", "Toolbar buttons have labels and the right roles."),
    ("Translations", "Add German and Japanese.", "Strings are extracted and both locales ship."),
    ("Onboarding checklist", "New users do not finish setup.", "A checklist on the home page raised completion."),
    ("CSV import", "Import contacts from a spreadsheet.", "The importer maps columns and reports bad rows."),
    ("Timezone bug in calendar", "Meetings show an hour late in summer.", "Daylight saving was applied twice; events store the zone id."),
    ("Permissions model", "Viewers can delete projects.", "Roles are checked on the server for every mutation."),
    ("Secrets in logs", "An API key was printed to the log.", "Secrets are redacted by type and the key was rotated."),
    ("Video calls drop", "Calls end after ten minutes.", "The NAT mapping timed out; keepalives are sent every 20 seconds."),
    ("Offline mode", "Edits are lost on the train.", "Edits queue locally and sync when the network returns."),
    ("Merge conflicts in docs", "Two people editing lose text.", "Documents use a CRDT, so both edits survive."),
    ("Printer support", "Labels print half width.", "The label DPI was hard-coded to 203."),
    ("Data deletion requests", "We need to erase a user on request.", "Erasure removes rows, files and search entries within a day."),
];

/// (what someone would type, title of the thread they mean)
const SEARCHES: &[(&str, &str)] = &[
    ("refresh token expired too early", "Session refresh bug"),
    ("users getting logged out after an hour", "Session refresh bug"),
    ("the thread about uploads failing on bad wifi", "Upload retries"),
    ("resume interrupted uploads", "Upload retries"),
    ("upgrade postgres to 16", "Postgres upgrade"),
    ("why was the orders page slow", "Slow orders query"),
    ("composite index for orders", "Slow orders query"),
    ("backup cron wrong timezone", "Nightly backup job"),
    ("exporting invoices to pdf", "Invoice PDF export"),
    ("yen totals rounding error", "Currency rounding"),
    ("customers charged twice by stripe", "Stripe webhooks"),
    ("dark theme system setting", "Dark mode"),
    ("app crashes when launching on an intel mac", "Crash on startup"),
    ("terminal using too much memory", "Memory leak in terminal"),
    ("flaky websocket test", "CI is flaky"),
    ("make CI builds faster", "Speed up CI"),
    ("apple notarization rejected", "Release notarization"),
    ("password reset emails going to spam", "Email deliverability"),
    ("rate limit per api key", "Rate limiting"),
    ("did we decide on graphql or rest", "GraphQL migration"),
    ("reduce kubernetes bill", "Kubernetes costs"),
    ("how long do we keep logs", "Log retention"),
    ("voiceover toolbar labels", "Accessibility audit"),
    ("german translation", "Translations"),
    ("import contacts from csv file", "CSV import"),
    ("calendar meetings one hour off during daylight saving", "Timezone bug in calendar"),
    ("viewers able to delete projects", "Permissions model"),
    ("api key leaked in the logs", "Secrets in logs"),
    ("video calls disconnecting after 10 minutes", "Video calls drop"),
    ("deleting a user's data when they ask", "Data deletion requests"),
];

#[test]
fn plain_language_searches_find_the_thread() {
    let index = SearchIndex::in_memory().unwrap();
    let now = Utc::now();
    for (i, (title, first, last)) in THREADS.iter().enumerate() {
        let at = now - Duration::hours(i as i64);
        let thread: Thread = serde_json::from_value(serde_json::json!({
            "id": format!("thread-{i}"),
            "title": title,
            "deviceId": "dev",
            "createdAt": at,
            "lastMessageAt": at,
            "archived": false,
        }))
        .unwrap();
        let ms = at.timestamp_millis();
        let entries = [
            entry(format!("{i}-a"), MessageRole::User, first, ms),
            entry(format!("{i}-b"), MessageRole::Assistant, last, ms + 1),
        ];
        index.index_chat(&thread, "completed", None, None, 0, &entries, &[]).unwrap();
    }

    let mut missed = Vec::new();
    for (search, want) in SEARCHES {
        let hits = index.search_threads(search, false, 25).unwrap();
        let titles: Vec<&str> = hits.iter().filter_map(|h| h.title.as_deref()).collect();
        if !titles.iter().take(3).any(|t| t == want) {
            missed.push(format!("{search:?} wanted {want:?}, got {titles:?}"));
        }
    }
    let found = SEARCHES.len() - missed.len();
    println!("found {found}/{} in the top 3\n{}", SEARCHES.len(), missed.join("\n"));
    assert!(found * 10 >= SEARCHES.len() * 9, "found {found}/{}:\n{}", SEARCHES.len(), missed.join("\n"));
}

/// (question, what was first decided, what replaced it, a word only the replacement has)
const DECISIONS: &[(&str, &str, &str, &str)] = &[
    ("What port does the gateway use?", "The gateway port is 8080.", "Moved it to 9313, Jenkins already had the old one.", "9313"),
    ("Which algorithm signs the tokens?", "Tokens are signed with HS256.", "Signing is Ed25519 now.", "Ed25519"),
    ("Which cache backend did we pick?", "We picked Memcached as the cache backend.", "Went with Valkey in the end, the cache needs persistence.", "Valkey"),
    ("How long do we keep logs?", "Keep logs for 30 days.", "Legal says 14 days for logs.", "14 days"),
    ("What is the upload size limit?", "Upload size limit: 50 MB.", "Let's make that limit 200 MB.", "200 MB"),
    ("Which region hosts the database?", "The database is hosted in us-east-1.", "Database lives in eu-west-1 as of today.", "eu-west-1"),
    ("What is the retry count for webhooks?", "Webhooks retry 3 times.", "Bumped webhook retries to 8.", "8"),
    ("Which font does the editor use?", "The editor font is Menlo.", "Berkeley Mono looks better in the editor, using that.", "Berkeley"),
    ("Who approves releases?", "Releases are approved by the platform team.", "From this week the release captain signs off each release.", "captain"),
    ("What is the branch naming rule?", "Branch names start with feature/.", "Branches are named after the ticket, like PAC-123.", "PAC-123"),
    ("Which queue runs the jobs?", "Jobs run on RabbitMQ.", "Put the jobs on SQS and deleted the broker.", "SQS"),
    ("When is the launch?", "The launch is on March 3.", "Launch slipped to March 17.", "March 17"),
    ("What is the default model?", "The default model is the small one.", "Default model: large. The small one missed too many cases.", "large"),
    ("Which library parses dates?", "Dates are parsed with moment.", "Swapped the date parsing over to Temporal.", "Temporal"),
    ("What timeout does the client use?", "The client timeout is 30 seconds.", "Client gives up after 5 seconds, 30 was painful.", "5 seconds"),
    ("How are passwords hashed?", "Passwords are hashed with bcrypt.", "Password hashing uses argon2id from this commit on.", "argon2id"),
    ("What colour is the primary button?", "The primary button is blue.", "Design wants the primary button green.", "green"),
    ("Which test runner do we use?", "The test runner is Jest.", "Ported the tests to Vitest, runner config is in the root.", "Vitest"),
    ("How often does sync run?", "Sync runs every 60 seconds.", "Sync is push based, no interval any more.", "push based"),
    ("What format are exports in?", "Exports are CSV.", "Exports should be Parquet, the CSVs were too big.", "Parquet"),
    ("Where are the secrets stored?", "Secrets are stored in the .env file.", "Secrets come from Vault.", "Vault"),
    ("What is the minimum macOS version?", "The minimum macOS version is 12.", "Raise the macOS floor to 14.", "14"),
    ("How many workers do we run?", "We run 4 workers.", "Scaled the workers to 12.", "12"),
    ("What does the free plan include?", "The free plan includes 3 projects.", "Free plan: one project, unlimited members.", "unlimited members"),
    ("Which licence are we using?", "The licence is MIT.", "Licence changed after review: Apache-2.0.", "Apache-2.0"),
    ("How do we store money amounts?", "Money amounts are stored as floats.", "Amounts are integers in minor units.", "minor units"),
    ("What is the API version prefix?", "The API prefix is /v1.", "New API routes sit under /2026-01.", "/2026-01"),
    ("Which device runs the build?", "The build runs on the Mac mini.", "Build box is the Linux server since Tuesday.", "Linux"),
    ("What is the ID format for orders?", "Order IDs are UUIDs.", "Order ids are ULIDs so they sort.", "ULID"),
    ("Do we support Windows?", "Windows is supported.", "We dropped Windows, nobody used it.", "dropped"),
];

#[test]
fn extract_shows_the_decision_that_stands() {
    const FILLER: &[&str] = &[
        "Reading the module first.",
        "Tests pass after that change.",
        "Can you also tidy the imports?",
        "Tidied, and the linter is quiet.",
        "Opened the pull request.",
    ];
    let mut missed = Vec::new();
    for (question, first, second, only_second) in DECISIONS {
        let mut texts: Vec<&str> = Vec::new();
        texts.extend((0..20).map(|i| FILLER[i % FILLER.len()]));
        texts.push(first);
        texts.extend((0..40).map(|i| FILLER[i % FILLER.len()]));
        texts.push(second);
        texts.extend((0..20).map(|i| FILLER[i % FILLER.len()]));
        let entries: Vec<SessionMessageEntry> = texts
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let role = if i % 2 == 0 { MessageRole::User } else { MessageRole::Assistant };
                entry(format!("m{i}"), role, t, 1_766_570_400_000 + i as i64 * 1000)
            })
            .collect();
        let got = extract_structured_evidence(&entries, question);
        if !got.matches.iter().any(|m| m.excerpt.contains(only_second)) {
            assert!(got.guidance.contains("newer messages do not match"), "{question:?}: {}", got.guidance);
            missed.push(format!("{question:?} lacks {second:?}"));
        }
    }
    // A replacement that shares no word with the question cannot be found by its words. Then the
    // guidance has to say there is more to read, which the loop checks.
    let shown = DECISIONS.len() - missed.len();
    println!("current decision shown in {shown}/{}\n{}", DECISIONS.len(), missed.join("\n"));
    assert!(shown * 10 >= DECISIONS.len() * 9, "{}", missed.join("\n"));
}
