//! Local, self-contained Markdown cards for IM replies.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tauri::AppHandle;

use super::format::{
    closes_fence, escape_html, fence_line, has_rich_markdown_structure, list_item, quote_line,
    render_inline, table_headers, table_row,
};
use super::types::ImT2iMode;

pub fn should_render_as_image(
    text: &str,
    supports_markdown: bool,
    mode: ImT2iMode,
    threshold_chars: usize,
) -> bool {
    match mode {
        ImT2iMode::Off => false,
        ImT2iMode::Always => text.chars().count() >= 20,
        ImT2iMode::Auto => {
            !supports_markdown
                && (text.chars().count() >= threshold_chars || has_rich_markdown_structure(text))
        }
    }
}

const CARD_HTML: &str = r#"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
<style>
  :root { color-scheme: light; }
  * { box-sizing: border-box; }
  body { margin: 0; padding: 20px; background: #fafaf9; color: #18181b;
    font: 16px/1.65 system-ui, "PingFang SC", "Microsoft YaHei", "Noto Sans CJK SC", sans-serif; }
  main { width: 100%; max-width: 640px; margin: auto; padding: 28px 32px;
    background: #ffffff; border: 1px solid #e4e4e7; border-radius: 12px; overflow-wrap: anywhere; }
  main > :first-child { margin-top: 0; }
  main > :last-child { margin-bottom: 0; }
  h1, h2, h3 { margin: 1.1em 0 .35em; line-height: 1.3; }
  h1 { font-size: 26px; } h2 { font-size: 21px; } h3 { font-size: 17px; }
  p, ul, ol, blockquote, pre, table { margin: .75em 0; }
  ul, ol { padding-left: 1.6em; }
  li + li { margin-top: .2em; }
  a { color: #255999; text-underline-offset: .16em; }
  blockquote { padding: .3em .9em; border-left: 3px solid #d4d4d8; color: #52525b; }
  pre, code { font-family: ui-monospace, "SFMono-Regular", Consolas, "Noto Sans Mono CJK SC", monospace;
    background: #f4f4f5; }
  code { padding: .12em .3em; border-radius: 4px; font-size: .9em; }
  pre { padding: 14px 16px; border: 1px solid #e4e4e7; border-radius: 8px;
    white-space: pre-wrap; overflow-wrap: anywhere; }
  pre code { padding: 0; }
  table { width: 100%; border-collapse: collapse; table-layout: fixed; font-size: 14px; }
  th, td { border: 1px solid #e4e4e7; padding: .5em .7em; text-align: left; vertical-align: top; }
  th { background: #f4f4f5; font-weight: 650; }
  tbody tr:nth-child(even) { background: #fafaf9; }
</style></head><body><main>
"#;

pub fn render_markdown_to_card_html(markdown: &str, title: Option<&str>) -> String {
    let mut html = String::from(CARD_HTML);
    if let Some(title) = title.map(str::trim).filter(|title| !title.is_empty()) {
        html.push_str("<h1>");
        html.push_str(&escape_html(title));
        html.push_str("</h1>\n");
    }

    let mut lines = markdown.lines().peekable();
    let mut paragraph = false;
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        let heading = heading(trimmed);
        let table = lines
            .peek()
            .filter(|_| line.contains('|'))
            .and_then(|separator| table_headers(line, separator));
        let fence = fence_line(line);
        let quote = quote_line(line);
        let item = list_item(line);
        if !trimmed.is_empty()
            && heading.is_none()
            && table.is_none()
            && fence.is_none()
            && quote.is_none()
            && item.is_none()
        {
            html.push_str(if paragraph { "<br>\n" } else { "<p>" });
            paragraph = true;
            render_inline(&mut html, trimmed);
            continue;
        }
        if paragraph {
            html.push_str("</p>\n");
            paragraph = false;
        }

        if let Some((marker, _)) = fence {
            html.push_str("<pre><code>");
            for code in lines.by_ref() {
                if closes_fence(code, marker) {
                    break;
                }
                html.push_str(&escape_html(code));
                html.push('\n');
            }
            html.push_str("</code></pre>\n");
        } else if let Some(headers) = table {
            lines.next();
            html.push_str("<table><thead><tr>");
            for header in &headers {
                html.push_str("<th>");
                render_inline(&mut html, header);
                html.push_str("</th>");
            }
            html.push_str("</tr></thead><tbody>");
            while let Some((cells, _)) = lines.peek().and_then(|line| table_row(line)) {
                lines.next();
                html.push_str("<tr>");
                for column in 0..headers.len() {
                    html.push_str("<td>");
                    if let Some(cell) = cells.get(column) {
                        render_inline(&mut html, cell);
                    }
                    html.push_str("</td>");
                }
                html.push_str("</tr>");
            }
            html.push_str("</tbody></table>\n");
        } else if let Some((tag, content)) = heading {
            inline_block(&mut html, tag, content);
        } else if let Some(quote) = quote {
            html.push_str("<blockquote>");
            render_inline(&mut html, quote);
            while let Some(quote) = lines.peek().and_then(|line| quote_line(line)) {
                html.push_str("<br>\n");
                render_inline(&mut html, quote);
                lines.next();
            }
            html.push_str("</blockquote>\n");
        } else if let Some((number, content)) = item {
            if let Some(number) = number {
                html.push_str(&format!("<ol start=\"{number}\">"));
            } else {
                html.push_str("<ul>");
            }
            inline_block(&mut html, "li", content);
            while let Some((_, content)) = lines
                .peek()
                .and_then(|line| list_item(line))
                .filter(|(next, _)| next.is_some() == number.is_some())
            {
                inline_block(&mut html, "li", content);
                lines.next();
            }
            html.push_str(if number.is_some() {
                "</ol>\n"
            } else {
                "</ul>\n"
            });
        }
    }
    if paragraph {
        html.push_str("</p>\n");
    }
    html.push_str("</main></body></html>");
    html
}

fn heading(line: &str) -> Option<(&'static str, &str)> {
    [("# ", "h1"), ("## ", "h2"), ("### ", "h3")]
        .into_iter()
        .find_map(|(marker, tag)| Some((tag, line.strip_prefix(marker)?)))
}

fn inline_block(html: &mut String, tag: &str, text: &str) {
    html.push_str(&format!("<{tag}>"));
    render_inline(html, text);
    html.push_str(&format!("</{tag}>\n"));
}

async fn sweep_stale_t2i_pngs(inbox_dir: &Path) {
    let Ok(mut entries) = tokio::fs::read_dir(inbox_dir).await else {
        return;
    };
    let cutoff = SystemTime::now().checked_sub(Duration::from_secs(300));
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !(name.starts_with("t2i-") && name.ends_with(".png")) {
            continue;
        }
        let Ok(meta) = entry.metadata().await else {
            continue;
        };
        let stale = meta
            .modified()
            .ok()
            .zip(cutoff)
            .is_some_and(|(modified, cutoff)| modified < cutoff);
        if stale {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

pub async fn render_markdown_to_temp_png(
    app: &AppHandle,
    inbox_dir: &Path,
    markdown: &str,
    title: Option<&str>,
) -> Result<PathBuf, String> {
    let html = render_markdown_to_card_html(markdown, title);
    let png = crate::html_render::render_html_card_png(app, &html, 680).await?;
    tokio::fs::create_dir_all(inbox_dir)
        .await
        .map_err(|err| err.to_string())?;
    sweep_stale_t2i_pngs(inbox_dir).await;
    let path = inbox_dir.join(format!("t2i-{}.png", uuid::Uuid::new_v4()));
    if let Err(err) = tokio::fs::write(&path, &png).await {
        let _ = tokio::fs::remove_file(&path).await;
        return Err(err.to_string());
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_mode_uses_unicode_length_and_actual_markdown_structure() {
        let table = "| 项目 | 结果 |\n| --- | :---: |\n| A | 通过 |";
        let empty_table = "| 项目 | 结果 |\n| --- | --- |";
        let code = "```rust\nlet n = 3;\n```";
        for rich in [table, empty_table, code] {
            assert!(should_render_as_image(rich, false, ImT2iMode::Auto, 320));
            assert!(!should_render_as_image(rich, true, ImT2iMode::Auto, 320));
            assert!(!should_render_as_image(rich, false, ImT2iMode::Off, 1));
        }
        assert!(!should_render_as_image(
            "A | B\n数据 | 数据",
            false,
            ImT2iMode::Auto,
            320
        ));
        assert!(!should_render_as_image(
            "inline ```code``` only",
            false,
            ImT2iMode::Auto,
            320
        ));
        assert!(!should_render_as_image(
            &"字".repeat(79),
            false,
            ImT2iMode::Auto,
            80
        ));
        assert!(should_render_as_image(
            &"字".repeat(80),
            false,
            ImT2iMode::Auto,
            80
        ));
        assert!(!should_render_as_image("好的", false, ImT2iMode::Always, 1));
        assert!(!should_render_as_image(
            &"字".repeat(19),
            true,
            ImT2iMode::Always,
            1
        ));
        assert!(should_render_as_image(
            &"字".repeat(20),
            true,
            ImT2iMode::Always,
            4000
        ));
    }

    #[test]
    fn card_renders_rich_blocks_and_escapes_external_content() {
        let html = render_markdown_to_card_html(
            concat!(
                "# 概览\n## 明细\n### 下一步\n\n",
                "**重点**，*说明*，`x < 2`，[文档](https://example.test?x=1&y=2)\n\n",
                "> 引用 **原文**\n\n- 一项\n- 二项\n\n3. 第三步\n4. 第四步\n\n",
                "| 名称 | 说明 |\n| --- | :---: |\n| 数据 | **结果** |\n",
                "\n```html\n<script>alert(1)</script>\n```\n\n",
                "<img src=x onerror=alert(1)> [危险](javascript:alert(1))"
            ),
            Some("收件箱 <今日> & 全部"),
        );

        for fragment in [
            "<h1>收件箱 &lt;今日&gt; &amp; 全部</h1>",
            "<h1>概览</h1>",
            "<h2>明细</h2>",
            "<h3>下一步</h3>",
            "<b>重点</b>，<i>说明</i>，<code>x &lt; 2</code>",
            "<a href=\"https://example.test?x=1&amp;y=2\">文档</a>",
            "<blockquote>引用 <b>原文</b></blockquote>",
            "<ul><li>一项</li>\n<li>二项</li>",
            "<ol start=\"3\"><li>第三步</li>\n<li>第四步</li>",
            "<table><thead><tr><th>名称</th><th>说明</th></tr></thead>",
            "<tbody><tr><td>数据</td><td><b>结果</b></td></tr></tbody></table>",
            "<pre><code>&lt;script&gt;alert(1)&lt;/script&gt;\n</code></pre>",
            "&lt;img src=x onerror=alert(1)&gt;",
        ] {
            assert!(html.contains(fragment), "{fragment}");
        }
        for unsafe_html in ["<img", "<script", "href=\"javascript:", "<link", "@import"] {
            assert!(!html.contains(unsafe_html), "{unsafe_html}");
        }
    }
}
