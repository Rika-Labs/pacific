fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let root = args.next().expect("store root");
    let thread_id = args.next().expect("thread id");
    let store = pacific_sync::DocsStore::open(std::path::PathBuf::from(root))?;
    let Some(bytes) = store.load_snapshot(&thread_id)? else {
        println!("NO SNAPSHOT for {thread_id}");
        return Ok(());
    };
    let raw = loro::LoroDoc::new();
    raw.import(&bytes)?;
    let doc = pacific_doc::SessionDoc::from_doc(raw);
    let entries = doc.read_entries()?;
    println!("== messages: {} ==", entries.len());
    for e in &entries {
        println!("  {} {:?} {:?}", e.id, e.role, e.status);
    }
    let commands = doc.read_commands()?;
    println!("== commands: {} ==", commands.len());
    for c in &commands {
        let processed = store.is_processed(&c.id).unwrap_or(false);
        println!(
            "  id={} kind={:?} status={:?} processed={} issued_at={} expires_at={:?} resolution={:?}",
            c.id,
            c.kind(),
            c.status,
            processed,
            c.issued_at,
            c.expires_at,
            c.resolution,
        );
    }
    Ok(())
}
