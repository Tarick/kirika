//! Read audio.cpp's embedded config.json without loading the tensor data.
//! The names and offsets arrays precede a concatenated byte array in v0.9.9.
use anyhow::{Context, Result, bail, ensure};
use std::{collections::BTreeMap, io::Read, os::unix::fs::OpenOptionsExt, path::Path};

fn number(input: &mut &[u8]) -> Result<usize> {
    let mut bytes = [0; 8];
    input.read_exact(&mut bytes)?;
    Ok(usize::try_from(u64::from_le_bytes(bytes))?)
}

fn array<'a>(data: &'a [u8], key: &str, kind: u32) -> Result<Option<(usize, &'a [u8])>> {
    let tag = [
        &(key.len() as u64).to_le_bytes()[..],
        key.as_bytes(),
        &9u32.to_le_bytes(), // GGUF_TYPE_ARRAY
        &kind.to_le_bytes(),
    ]
    .concat();
    let Some(pos) = data.windows(tag.len()).position(|w| w == tag) else {
        return Ok(None);
    };
    let mut rest = &data[pos + tag.len()..];
    Ok(Some((number(&mut rest)?, rest)))
}

fn config(data: &[u8]) -> Result<Option<&[u8]>> {
    let Some((count, mut names)) = array(data, "audiocpp.embedded_files.names", 8)? else {
        return Ok(None);
    };
    ensure!(count <= 4096, "too many embedded files");
    let mut index = None;
    for i in 0..count {
        let len = number(&mut names)?;
        let (name, rest) = names
            .split_at_checked(len)
            .context("invalid embedded file name")?;
        if name == b"config.json" {
            ensure!(index.replace(i).is_none(), "duplicate embedded config");
        }
        names = rest;
    }
    let Some(i) = index else { return Ok(None) };
    let (n, offsets) =
        array(data, "audiocpp.embedded_files.offsets", 10)?.context("missing embedded offsets")?;
    ensure!(n == count + 1, "invalid embedded offset count");
    let mut offset = offsets.get(i * 8..).context("invalid embedded offset")?;
    let start = number(&mut offset)?;
    let end = number(&mut offset)?;
    let (size, bytes) =
        array(data, "audiocpp.embedded_files.data", 0)?.context("missing embedded data")?;
    ensure!(
        start < end && end <= size && end - start <= 1024 * 1024,
        "invalid embedded config range"
    );
    Ok(Some(
        bytes
            .get(start..end)
            .context("embedded config outside bounded metadata")?,
    ))
}

/// None means an older layout, an empty list means a known Base checkpoint.
pub(crate) fn speakers(path: &Path) -> Result<Option<Vec<String>>> {
    let mut data = Vec::new();
    let file = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    ensure!(file.metadata()?.is_file(), "expected a regular model file");
    file.take(8 * 1024 * 1024).read_to_end(&mut data)?;
    parse(&data)
}

fn parse(data: &[u8]) -> Result<Option<Vec<String>>> {
    if !data.starts_with(b"GGUF") {
        return Ok(None);
    }
    let Some(bytes) = config(data)? else {
        return Ok(None);
    };
    let json: serde_json::Value =
        serde_json::from_slice(bytes).context("invalid embedded Qwen config")?;
    match json["tts_model_type"].as_str() {
        Some("base") => return Ok(Some(vec![])),
        Some("custom_voice") => (),
        Some(kind) => bail!("Qwen {kind} cannot be registered for notification speech"),
        None => return Ok(None),
    }
    let ids: BTreeMap<String, u32> =
        serde::Deserialize::deserialize(&json["talker_config"]["spk_id"])
            .context("invalid CustomVoice speaker table")?;
    ensure!(!ids.is_empty(), "empty CustomVoice speaker table");
    let mut names = ids
        .into_keys()
        .map(|name| {
            crate::speech::voice_name(&name).map_err(anyhow::Error::msg)?;
            Ok(name.to_ascii_lowercase())
        })
        .collect::<Result<Vec<_>>>()?;
    names.sort();
    ensure!(
        names.windows(2).all(|pair| pair[0] != pair[1]),
        "duplicate Qwen speaker"
    );
    Ok(Some(names))
}
