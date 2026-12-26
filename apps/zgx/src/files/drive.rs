// Keep Drive snapshots where the existing image viewer and attachment uploader
// can read them. Neither the Drive path nor the remote id is a local path.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use zgx_script::{ScriptHost, Value};

pub(super) fn install(host: &ScriptHost) {
    host.async_action("files.drive_snapshot", |arg| {
        let dir = super::image_dir();
        let text = arg.field("text").map(crate::auth::text);
        let data = arg.field("base64").map(crate::auth::text);
        let name = super::text(arg.field("name"));
        let preview = arg.field("preview").is_some_and(Value::truthy);
        async move {
            let dir = dir?;
            let (tx, mut rx) = zgx::task::latest();
            std::thread::spawn(move || {
                tx.send(snapshot(&dir, text, data, &name, preview));
            });
            let (path, text) = rx.recv().await.ok_or("Could not read Drive file")??;
            Ok::<_, String>(Value::record([
                ("src", path.as_deref().map_or(Value::Nil, Value::from)),
                ("text", text.as_deref().map_or(Value::Nil, Value::from)),
            ]))
        }
    });
}

fn snapshot(
    dir: &std::path::Path,
    text: Option<String>,
    data: Option<String>,
    name: &str,
    preview: bool,
) -> Result<(Option<String>, Option<String>), String> {
    let bytes = match (text, data) {
        (Some(t), None) => t.into_bytes(),
        (None, Some(b)) => STANDARD.decode(b).map_err(|_| "Invalid Drive file")?,
        _ => return Err("Missing or ambiguous Drive content".into()),
    };
    let mime = match name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        _ if preview => {
            let text = if bytes.contains(&0) {
                None
            } else {
                String::from_utf8(bytes).ok()
            };
            return Ok((None, text));
        }
        _ => "application/octet-stream",
    };
    let hash = format!("{:x}", Sha256::digest(&bytes));
    let path = super::keep_image_in(dir, &hash, mime, &bytes)?;
    Ok((Some(path.to_string_lossy().into_owned()), None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_decode_utf8_without_lossy_binary_edits() {
        let dir = tempfile::tempdir().unwrap();
        let preview =
            |data: &str| snapshot(dir.path(), None, Some(data.to_string()), "notes.md", true);
        assert_eq!(preview("aGk="), Ok((None, Some("hi".to_string()))));
        assert_eq!(preview("AA=="), Ok((None, None)));
        assert_eq!(preview("/w=="), Ok((None, None)));
        assert!(preview("bad!").is_err());
        let (path, _) = snapshot(
            dir.path(),
            Some("hello".into()),
            None,
            "../../other.txt",
            false,
        )
        .unwrap();
        let file = std::path::PathBuf::from(path.unwrap());
        assert_eq!(file.parent(), Some(dir.path()));
        assert_eq!(std::fs::read(file).unwrap(), b"hello");
        assert!(snapshot(dir.path(), None, None, "missing", false).is_err());
    }
}
