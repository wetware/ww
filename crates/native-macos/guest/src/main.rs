//! The guest kernel executes /init. Only a pinned OCI reference and UTC seconds
//! are accepted from the launcher. No executable selection or bind paths.

#[cfg(target_os = "linux")]
mod boot;
#[cfg(all(target_os = "linux", feature = "observe"))]
mod observe;

#[cfg(any(test, target_os = "linux"))]
fn parameters(line: &str) -> Option<(&str, i64)> {
    let mut image = None;
    let mut epoch = None;
    for arg in line.split_ascii_whitespace() {
        if let Some(value) = arg.strip_prefix("ww.image=") {
            let (repo, hash) = value.split_once("@sha256:")?;
            if !repo.contains('/')
                || !repo
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"./_:-".contains(&c))
                || hash.len() != 64
                || !hash
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                || image.replace(value).is_some()
            {
                return None;
            }
        } else if let Some(value) = arg.strip_prefix("ww.epoch=") {
            if epoch.replace(value.parse().ok()?).is_some() {
                return None;
            }
        } else if arg.starts_with("ww.") {
            return None;
        }
    }
    Some((image?, epoch.filter(|t| *t > 0)?))
}

#[cfg(target_os = "linux")]
fn main() {
    if std::process::id() != 1 {
        eprintln!("ww-init: expected PID 1");
        std::process::exit(1);
    }
    let error = boot::start().unwrap_err();
    eprintln!("ww-init: boot failed: {error}");
    // Returning from PID 1 panics the guest. The launcher owns the deadline.
    std::process::exit(1);
}

#[cfg(not(target_os = "linux"))]
fn main() {
    panic!("ww-native-init is a Linux guest executable");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requires_unique_parameters_and_pinned_image() {
        let image = format!("docker.io/library/alpine@sha256:{}", "a".repeat(64));
        let input = format!("console=hvc0 ww.epoch=42 ww.image={image} quiet");
        assert_eq!(parameters(&input), Some((image.as_str(), 42)));
        for bad in [
            format!("{input} ww.epoch=44"),
            format!("{input} ww.image={image}"),
            format!("{input} ww.init=/bin/sh"),
            input.replace("42", "-1"),
            input.replace(&image, "alpine:latest"),
            input.replace("@sha256:a", "@sha256:g"),
            input.replace("@sha256:a", "@sha256:"),
            input.replace("ww.epoch=42", ""),
            input.replace("ww.image=", ""),
        ] {
            assert!(parameters(&bad).is_none());
        }
    }
}
