use super::*;

pub(super) fn roots(id: &str, home: &Path, configured: Option<String>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let bases = std::iter::once(home.join(".t3")).chain(configured.map(|v| expand(&v, home)));
    for base in bases.filter(|p| p.is_absolute()) {
        for state in [base.join("userdata"), base.join("dev")] {
            if id == "antigravity" {
                if let Ok(entries) = fs::read_dir(state.join("providers/antigravity")) {
                    paths.extend(
                        entries
                            .flatten()
                            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                            .map(|e| e.path().join("antigravity-acp/conversations")),
                    );
                }
            } else if let Ok(data) = fs::read(state.join("settings.json")) {
                let Ok(settings) = serde_json::from_slice::<Value>(&data) else {
                    continue;
                };
                for instance in settings["providerInstances"]
                    .as_object()
                    .into_iter()
                    .flat_map(|v| v.values())
                    .filter(|v| v["driver"] == "pi")
                {
                    let env = |key: &str| {
                        instance["environment"]
                            .as_array()?
                            .iter()
                            .find(|e| e["name"] == key)?["value"]
                            .as_str()
                    };
                    let instance_home = env(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                        .map(Path::new)
                        .filter(|p| p.is_absolute())
                        .unwrap_or(home);
                    if let Some(dir) = session_arg(string(&instance["config"], "launchArgs")) {
                        paths.push(expand(&dir, instance_home));
                    }
                    if let Some(dir) = env("PI_CODING_AGENT_SESSION_DIR") {
                        paths.push(expand(dir, instance_home));
                    } else {
                        paths.push(
                            env("PI_CODING_AGENT_DIR")
                                .map(|dir| expand(dir, instance_home))
                                .unwrap_or_else(|| instance_home.join(".pi/agent"))
                                .join("sessions"),
                        );
                    }
                }
            }
        }
    }
    paths.retain(|p| p.is_absolute());
    paths
}

// T3 launch arguments allow quoted spaces and preserve backslashes in Windows paths.
fn session_arg(args: &str) -> Option<String> {
    let mut chars = args.chars().peekable();
    let mut quote = None;
    let mut word = String::new();
    let mut words = Vec::new();
    while let Some(c) = chars.next() {
        if quote == Some(c) {
            quote = None;
        } else if quote.is_none() && matches!(c, '\'' | '"') {
            quote = Some(c);
        } else if quote.is_none() && c.is_whitespace() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
        } else if c == '\\'
            && chars.peek().is_some_and(|&n| match quote {
                None => n.is_whitespace() || matches!(n, '\'' | '"'),
                Some('"') => matches!(n, '\\' | '"' | '$' | '\x60'),
                _ => false,
            })
        {
            word.push(chars.next().unwrap());
        } else {
            word.push(c);
        }
    }
    words.push(word);
    let mut iter = words.iter();
    let mut result = None;
    while let Some(word) = iter.next() {
        if word == "--" {
            break;
        }
        if word == "--session-dir" {
            result = iter.next().cloned();
        } else if let Some(path) = word.strip_prefix("--session-dir=") {
            result = Some(path.into());
        }
    }
    result.filter(|s| !s.is_empty())
}
