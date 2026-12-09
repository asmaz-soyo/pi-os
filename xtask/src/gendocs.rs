//! `docs/generated/` のドキュメントを、コードから作る(`cargo xtask docs`)。
//!
//! - システムコールの対応表:カーネルの `syscall::TABLE`
//! - トレースポイントの一覧:カーネルの `trace::TRACEPOINTS`
//! - BSP の対応表:各 BSP の `Cargo.toml`(使うドライバ)と `src/main.rs`(`impl boot::Board` と
//!   アドレスの定数)。BSP のクレートは aarch64 専用でリンクできないので、ソースを読む

use crate::{Bsp, Step};
use std::path::Path;

/// 自動生成のシステムコール表の置き場所
pub const SYSCALL_DOC: &str = "docs/generated/syscalls.md";
/// BSP の対応表
pub const BSP_DOC: &str = "docs/generated/bsp.md";
/// トレースポイントの一覧
pub const TRACEPOINT_DOC: &str = "docs/generated/tracepoints.md";

/// mdBook の目次(`docs/book.toml` の本の、章の並び)
pub const BOOK_SUMMARY: &str = "docs/SUMMARY.md";

/// 生成するドキュメント(この順で作る)
pub const GENERATED_DOCS: [&str; 4] = [SYSCALL_DOC, BSP_DOC, TRACEPOINT_DOC, BOOK_SUMMARY];

const HEADER: &str = "<!-- cargo xtask docs で生成。手で編集しない -->\n";

pub fn docs_steps(check: bool) -> Vec<Step> {
    GENERATED_DOCS
        .iter()
        .map(|path| Step::GenerateDocs {
            path: path.to_string(),
            check,
        })
        .collect()
}

/// `path` のドキュメントの中身を作る。`root` はリポジトリのルート(BSP のソースを読む)
pub fn render_doc(path: &str, root: &Path) -> Result<String, String> {
    match path {
        SYSCALL_DOC => Ok(syscall_table_markdown()),
        TRACEPOINT_DOC => Ok(tracepoint_table_markdown()),
        BSP_DOC => {
            let read = |rel: String| {
                std::fs::read_to_string(root.join(&rel)).map_err(|e| format!("{rel}: {e}"))
            };
            let mut sources = Vec::new();
            for bsp in Bsp::ALL {
                let dir = bsp.name();
                sources.push((
                    bsp.name(),
                    read(format!("bsp/{dir}/Cargo.toml"))?,
                    read(format!("bsp/{dir}/src/main.rs"))?,
                ));
            }
            let sources: Vec<BspSource> = sources
                .iter()
                .map(|(name, cargo_toml, main_rs)| BspSource {
                    name,
                    cargo_toml,
                    main_rs,
                })
                .collect();
            Ok(bsp_table_markdown(&sources))
        }
        BOOK_SUMMARY => Ok(book_summary(&book_pages(root)?)),
        other => Err(format!("{other}: not a generated document")),
    }
}

/// カーネルのシステムコール表から作る Markdown。
pub fn syscall_table_markdown() -> String {
    let mut md = format!(
        "{HEADER}# 実装済みのシステムコール\n\n\
         番号は Linux AArch64 と同じ。表の元は `kernel/src/syscall/mod.rs` の `TABLE`。\n\n\
         | 番号 | 名前 | 引数の数 |\n| --- | --- | --- |\n"
    );
    for s in kernel::syscall::TABLE {
        md.push_str(&format!("| {} | `{}` | {} |\n", s.nr, s.name, s.args));
    }
    md.push_str(&format!("\n合計 {} 個\n", kernel::syscall::TABLE.len()));
    md
}

/// カーネルのトレースポイントの表から作る Markdown。
pub fn tracepoint_table_markdown() -> String {
    let mut md = format!(
        "{HEADER}# トレースポイント\n\n\
         `echo <種類> > /proc/pios/trace` で選んで記録し、`cat /proc/pios/trace` で読む\
         (`all` で全部、`off` で止める)。表の元は `kernel/src/trace.rs` の `TRACEPOINTS`。\
         `trace` feature を外すと、どれも記録しない。\n\n\
         | 種類 | 出来事 | 行に出るもの | 置いた場所 |\n| --- | --- | --- | --- |\n"
    );
    for t in kernel::trace::TRACEPOINTS {
        md.push_str(&format!(
            "| `{}` | `{}` | {} | {} |\n",
            t.category, t.event, t.fields, t.at
        ));
    }
    md
}

/// 1 つの BSP のソース
pub struct BspSource<'a> {
    pub name: &'a str,
    pub cargo_toml: &'a str,
    pub main_rs: &'a str,
}

/// `impl boot::Board` の 1 つの項目
#[derive(Debug, Clone, PartialEq, Eq)]
enum Item {
    /// 定数か型:名前と値
    Value(String, String),
    /// BSP が書いた関数(中身は見せない)
    Function(String),
}

/// `Cargo.toml` のうち、`drivers/` の下のクレートへの依存
fn drivers(cargo_toml: &str) -> Vec<String> {
    cargo_toml
        .lines()
        .filter(|l| l.contains("/drivers/"))
        .filter_map(|l| l.split('=').next())
        .map(|n| n.trim().to_string())
        .collect()
}

/// 空白(改行を含む)を 1 つの空白にまとめる
fn squeeze(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `const NAME: T = V;` / `type NAME = V;` の文から (名前, 値) を取り出す。
/// const には型が要る(Rust の const はかならず型を書く。文字列の中の JavaScript などを拾わない)
fn split_item(stmt: &str) -> Option<(String, String)> {
    let stmt = squeeze(stmt.trim_end_matches(';'));
    let (rest, typed) = match stmt.strip_prefix("const ") {
        Some(r) => (r, true),
        None => (stmt.strip_prefix("type ")?, false),
    };
    let (lhs, value) = rest.split_once(" = ")?;
    let name = match lhs.split_once(':') {
        Some((n, _)) => n,
        None if !typed => lhs,
        None => return None,
    };
    Some((name.trim().to_string(), value.trim().to_string()))
}

/// `impl boot::Board for ...` の中の項目(書いた順)
fn board_items(main_rs: &str) -> Vec<Item> {
    let mut items = Vec::new();
    let Some(start) = main_rs.find("impl boot::Board for") else {
        return items;
    };
    let body = &main_rs[start..];
    let body = &body[body.find('{').map_or(0, |i| i + 1)..];
    let mut lines = body.lines();
    while let Some(line) = lines.next() {
        let t = line.trim();
        if line.starts_with('}') {
            break; // impl の終わり
        }
        if t.starts_with("const ") || t.starts_with("type ") {
            let mut stmt = String::from(t);
            while !stmt.ends_with(';') {
                match lines.next() {
                    Some(l) => {
                        stmt.push(' ');
                        stmt.push_str(l.trim());
                    }
                    None => break,
                }
            }
            if let Some((name, value)) = split_item(&stmt) {
                items.push(Item::Value(name, value));
            }
        } else if let Some(rest) = t.strip_prefix("fn ") {
            let name = rest.split('(').next().unwrap_or(rest).trim();
            items.push(Item::Function(name.to_string()));
            // 中身を読み飛ばす(波かっこを数える)
            let mut depth = t.matches('{').count() as i32 - t.matches('}').count() as i32;
            while depth > 0 {
                let Some(l) = lines.next() else { break };
                depth += l.matches('{').count() as i32 - l.matches('}').count() as i32;
            }
        }
    }
    items
}

/// ファイルの一番外側の `const` と、その直前の `///` の説明(アドレスやクロックなどの配線)
fn top_level_consts(main_rs: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let mut doc: Vec<&str> = Vec::new();
    for line in main_rs.lines() {
        if line.starts_with("#[cfg(test)]") {
            break; // ここから先はテスト
        }
        if let Some(d) = line.strip_prefix("///") {
            doc.push(d.trim());
            continue;
        }
        if line.starts_with("const ")
            && let Some((name, value)) = split_item(line)
        {
            out.push((name, value, doc.join(" ")));
        }
        doc.clear();
    }
    out
}

/// BSP を横に並べた対応表
pub fn bsp_table_markdown(bsps: &[BspSource]) -> String {
    let names: Vec<&str> = bsps.iter().map(|b| b.name).collect();
    let head = |first: &str| {
        let mut h = format!("| {first} | {} |\n|", names.join(" | "));
        for _ in 0..=names.len() {
            h.push_str(" --- |");
        }
        h.push('\n');
        h
    };
    let mut md = format!(
        "{HEADER}# BSP の対応表\n\n\
         BSP は「どのドライバをどのアドレスで使うか」の配線だけを持つ。表の元は、各 BSP の \
         `Cargo.toml`(使うドライバ)と `src/main.rs`(`impl boot::Board` と、アドレスなどの定数)。\
         「(既定)」は、BSP が書かずに `boot::Board` の既定のものを使う項目。\n"
    );

    // ドライバ
    md.push_str("\n## 使うドライバ\n\n");
    md.push_str(&head("ドライバ"));
    let per_bsp: Vec<Vec<String>> = bsps.iter().map(|b| drivers(b.cargo_toml)).collect();
    let mut all: Vec<&String> = Vec::new();
    for d in per_bsp.iter().flatten() {
        if !all.contains(&d) {
            all.push(d);
        }
    }
    for d in all {
        let cells: Vec<&str> = per_bsp
            .iter()
            .map(|ds| if ds.contains(d) { "✓" } else { "—" })
            .collect();
        md.push_str(&format!("| `{d}` | {} |\n", cells.join(" | ")));
    }

    // Board の定数と型、関数
    let items: Vec<Vec<Item>> = bsps.iter().map(|b| board_items(b.main_rs)).collect();
    let mut values: Vec<String> = Vec::new();
    let mut functions: Vec<String> = Vec::new();
    for item in items.iter().flatten() {
        match item {
            Item::Value(n, _) if !values.contains(n) => values.push(n.clone()),
            Item::Function(n) if !functions.contains(n) => functions.push(n.clone()),
            _ => {}
        }
    }
    md.push_str("\n## Board の定数と型\n\n");
    md.push_str(&head("項目"));
    for name in &values {
        let cells: Vec<String> = items
            .iter()
            .map(|its| {
                its.iter()
                    .find_map(|i| match i {
                        Item::Value(n, v) if n == name => Some(format!("`{v}`")),
                        _ => None,
                    })
                    .unwrap_or_else(|| "(既定)".to_string())
            })
            .collect();
        md.push_str(&format!("| `{name}` | {} |\n", cells.join(" | ")));
    }
    md.push_str("\n## BSP が書いた関数\n\n");
    md.push_str(&head("関数"));
    for name in &functions {
        let cells: Vec<&str> = items
            .iter()
            .map(|its| {
                if its.contains(&Item::Function(name.clone())) {
                    "✓"
                } else {
                    "(既定)"
                }
            })
            .collect();
        md.push_str(&format!("| `{name}` | {} |\n", cells.join(" | ")));
    }

    // アドレスなどの定数(BSP ごと)
    md.push_str("\n## アドレスなどの定数\n");
    for b in bsps {
        md.push_str(&format!(
            "\n### {}\n\n| 名前 | 値 | 説明 |\n| --- | --- | --- |\n",
            b.name
        ));
        for (name, value, doc) in top_level_consts(b.main_rs) {
            md.push_str(&format!("| `{name}` | `{value}` | {doc} |\n"));
        }
    }
    md
}

/// リポジトリのルート
pub fn root_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives directly under the workspace root")
        .to_path_buf()
}

/// 本に入れるページ:docs の中の Markdown の (docs からのパス, 最初の見出し)
pub fn book_pages(root: &Path) -> Result<Vec<(String, String)>, String> {
    let docs = root.join("docs");
    let mut pages = Vec::new();
    for dir in ["", "milestones", "notes", "adr", "generated"] {
        let entries = std::fs::read_dir(docs.join(dir)).map_err(|e| format!("docs/{dir}: {e}"))?;
        for entry in entries {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.extension().is_none_or(|e| e != "md") {
                continue;
            }
            let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
            let title = text
                .lines()
                .find_map(|l| l.strip_prefix("# "))
                .unwrap_or("")
                .trim()
                .to_string();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let rel = if dir.is_empty() {
                name
            } else {
                format!("{dir}/{name}")
            };
            pages.push((rel, title));
        }
    }
    Ok(pages)
}

/// ノートのファイル名の並べ方:(フェーズ・マイルストーン, 番号)。`p2-9` は `p2-10` より前
fn note_key(name: &str) -> (String, u32) {
    let mut parts = name.split('-');
    let group = parts.next().unwrap_or("").to_string();
    let number = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    (group, number)
}

/// mdBook の目次(SUMMARY.md)。教科書のように、はじめに → フェーズ1(マイルストーンと、その中の
/// ノート)→ フェーズ2 → フェーズ3 → ADR → 自動生成の一覧、の順に並べる
pub fn book_summary(pages: &[(String, String)]) -> String {
    let title = |path: &str| {
        pages
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, t)| t.clone())
            .unwrap_or_else(|| path.to_string())
    };
    let link = |path: &str| format!("[{}]({path})", title(path));
    let in_dir = |dir: &str| {
        let mut v: Vec<&str> = pages
            .iter()
            .filter_map(|(p, _)| {
                p.strip_prefix(dir)
                    .filter(|n| !n.contains('/'))
                    .map(|_| p.as_str())
            })
            .collect();
        v.sort_by_key(|p| {
            let name = p.rsplit('/').next().unwrap_or(p);
            (name != "README.md", note_key(name), name.to_string())
        });
        v
    };
    let notes = in_dir("notes/");
    let notes_of = |group: &str| -> Vec<&str> {
        notes
            .iter()
            .copied()
            .filter(|p| note_key(&p["notes/".len()..]).0 == group)
            .collect()
    };
    let mut md = format!("{HEADER}# Summary\n\n");
    md.push_str(&format!("{}\n", link("concept.md")));
    // 全体の説明(あるものだけ。実機検証の計画は計画書の続き)
    for p in ["architecture.md", "plan.md", "plan-hardware.md"] {
        if pages.iter().any(|(path, _)| path == p) {
            md.push_str(&format!("- {}\n", link(p)));
        }
    }

    md.push_str("\n# フェーズ1:qjs hello.js まで\n\n");
    let milestones = in_dir("milestones/");
    let mut groups: Vec<String> = notes
        .iter()
        .map(|p| note_key(&p["notes/".len()..]).0)
        .filter(|g| g.starts_with('m'))
        .collect();
    groups.dedup();
    for m in milestones.iter().filter(|p| p.ends_with("README.md")) {
        md.push_str(&format!("- {}\n", link(m)));
    }
    for g in groups {
        let milestone = milestones
            .iter()
            .find(|p| p["milestones/".len()..].starts_with(&format!("{g}-")));
        let indent = match milestone {
            Some(m) => {
                md.push_str(&format!("- {}\n", link(m)));
                "  "
            }
            None => "",
        };
        for n in notes_of(&g) {
            md.push_str(&format!("{indent}- {}\n", link(n)));
        }
    }
    for (group, heading) in [
        ("p2", "フェーズ2:Linux のプログラムを無改造で"),
        ("p3", "フェーズ3:観察と計測、マルチコア"),
    ] {
        md.push_str(&format!("\n# {heading}\n\n"));
        for n in notes_of(group) {
            md.push_str(&format!("- {}\n", link(n)));
        }
    }
    md.push_str("\n# 設計判断(ADR)\n\n");
    for a in in_dir("adr/")
        .into_iter()
        .filter(|p| !p.ends_with("template.md"))
    {
        md.push_str(&format!("- {}\n", link(a)));
    }
    md.push_str("\n# 自動生成の一覧\n\n");
    for g in in_dir("generated/") {
        md.push_str(&format!("- {}\n", link(g)));
    }
    md
}
