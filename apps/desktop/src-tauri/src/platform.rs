pub(crate) fn configure_webkit() {
    // On affected Linux graphics stacks, DMA-BUF presentation can stop updating
    // after a window is unmapped and restored. Set the compatible default before
    // GTK/WebKit create any windows or threads, keeping an explicit user override.
    #[cfg(target_os = "linux")]
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::process::Command;

    const DMABUF: &str = "WEBKIT_DISABLE_DMABUF_RENDERER";
    const EXPECTED: &str = "PONTA_TEST_EXPECTED_DMABUF";

    // Each check has its own process so the test suite never races on env vars.
    fn check_environment(existing: Option<&str>, expected: &str) {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child.arg("renderer_environment_child").arg("--nocapture");
        child.env_remove(DMABUF).env(EXPECTED, expected);
        if let Some(value) = existing {
            child.env(DMABUF, value);
        }
        let output = child.output().unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn linux_defaults_to_the_compatible_webkit_renderer() {
        check_environment(None, "1");
    }

    #[test]
    fn linux_preserves_explicit_webkit_renderer_overrides() {
        for value in ["0", "1", ""] {
            check_environment(Some(value), value);
        }
    }

    #[test]
    fn renderer_environment_child() {
        let Some(expected) = std::env::var_os(EXPECTED) else {
            return;
        };
        configure_webkit();
        assert_eq!(std::env::var_os(DMABUF), Some(expected));
    }
}
