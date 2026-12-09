//! AllStarLink external directory file format shared by host and Product.

/// Extract the first record for the exact remote node in an Asterisk `[extnodes]` section.
pub fn directory_record<'a>(contents: &'a str, remote: &str) -> Option<&'a str> {
    let mut extnodes = false;
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    for line in contents.lines() {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            extnodes = &line[1..line.len() - 1] == "extnodes";
            continue;
        }
        if !extnodes || line.is_empty() || line.starts_with([';', '#']) {
            continue;
        }
        let Some((node, value)) = line.split_once('=') else {
            continue;
        };
        if node.trim() == remote {
            return Some(value.trim());
        }
    }
    None
}
