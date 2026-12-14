use regex::Regex;
use std::sync::LazyLock;

/// Report a possible mismatch without altering a provider's answer.
/// Named and explicitly indexed tokens may move. Unnumbered printf
/// arguments are positional, so their order also matters.
pub fn format_arguments_changed(source: &str, output: &str) -> bool {
    if !source.contains(['%', '{']) {
        return false;
    }
    let original = arguments(source);
    (!original.0.is_empty() || !original.1.is_empty()) && original != arguments(output)
}

fn arguments(text: &str) -> (Vec<&str>, Vec<&str>) {
    static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"%%|%(?:[1-9][0-9]*\$)?[-+#0]*(?:[0-9]+|\*)?(?:\.(?:[0-9]+|\*))?(?:hh|ll|[hljztL])?[diuoxXfFeEgGcsp]|\$?\{(?:[a-zA-Z_][a-zA-Z0-9_]*|[0-9]+)\}")
            .expect("valid placeholder pattern")
    });
    let mut ordered = Vec::new();
    let mut named = Vec::new();
    for hit in TOKENS.find_iter(text) {
        let item = hit.as_str();
        if item.starts_with('%')
            && item != "%%"
            && text[..hit.start()].ends_with(|c: char| c.is_ascii_digit())
            && text[hit.end()..].starts_with(|c: char| c.is_ascii_alphabetic())
        {
            continue;
        }
        if item.starts_with('%') && !item.contains('$') && item != "%%" {
            ordered.push(item);
        } else {
            named.push(item);
        }
    }
    named.sort_unstable();
    (ordered, named)
}

#[cfg(test)]
mod tests {
    use super::format_arguments_changed as changed;

    #[test]
    fn damaged_or_reordered_parameters_need_review_but_plain_percentages_do_not() {
        for (a, b) in [
            (
                "Processed %d rows in %.2f seconds.",
                "在 %.2f 秒内处理了 %d 行。",
            ),
            ("Delay %dms", "延时毫秒"),
            ("Saved %d of %d pages", "保存了 %d 页"),
            ("Delete {name}?", "删除 {name)？"),
            ("File %s: %.1f MB", "%s：%f MB"),
            ("User ${name}", "用户 {name}"),
            ("%d%% complete", "已完成 %d%"),
        ] {
            assert!(changed(a, b), "{a}");
        }
        for (a, b) in [
            ("Save 15% on the first stay", "首次入住八五折"),
            ("10%off", "九折"),
            ("Elapsed %.2f seconds", "耗时 %.2fs"),
            ("Delay %dms", "延迟 %d 毫秒"),
            ("%d rows in %.2f seconds", "处理了%d行，耗时%.2f秒"),
            ("%1$s: %2$d files", "%2$d 个文件来自 %1$s"),
            ("{count} files from {name}", "{name} 的 {count} 个文件"),
            ("{name}: {name}", "{name}：{name}"),
            ("Download %d%%", "已下载 %d%%"),
        ] {
            assert!(!changed(a, b), "{a}");
        }
    }
}
