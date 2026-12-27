//! A small declaration index for local navigation. Patterns are anchored to
//! declarations and skip comments. No language server or project process runs.
use regex::Regex;
use std::sync::LazyLock;

pub(super) struct Symbol {
    pub name: String,
    pub line: usize,
}

fn pattern(ext: &str) -> Option<&'static Regex> {
    macro_rules! re {
        ($pattern:literal) => {{
            static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).unwrap());
            &*RE
        }};
    }
    Some(match ext {
        "rs" => re!(
            r"^(?:(?:pub(?:\([^)]*\))?|async|const|unsafe|extern|default)\s+)*(?:fn|struct|enum|union|trait|type|mod|static(?:\s+mut)?|const|macro_rules!)\s+(?:r#)?([\w]+)"
        ),
        "js" | "mjs" | "cjs" | "ts" | "mts" | "cts" | "tsx" | "jsx" | "vue" | "svelte" => re!(
            r"^(?:(?:export|default|async|declare|abstract)\s+)*(?:function(?:\s*\*\s*|\s+)|(?:class|interface|type|enum|const|let|var|namespace)\s+)([\w$]+)"
        ),
        "py" | "pyi" => re!(r"^(?:async\s+)?(?:def|class)\s+([\w]+)"),
        "go" => re!(r"^(?:func(?:\s*\([^)]*\))?|type|const|var)\s+([\w]+)"),
        "rb" => re!(r"^(?:def|class|module)\s+(?:self\.)?([\w:!?=]+)"),
        "kt" | "kts" | "swift" | "scala" | "php" => re!(
            r"^(?:(?:public|open|private|internal|fileprivate|abstract|static|async|data|final|suspend|override)\s+)*(?:fn|fun|func|function|class|enum|interface|protocol|struct|object|trait|typealias)\s+(\w+)"
        ),
        "java" | "c" | "h" | "cpp" | "cxx" | "cc" | "hpp" | "cs" => re!(
            r"^(?:(?:public|private|static|final|inline|virtual|abstract|override|extern|const|async|internal|protected)\s+)*(?:class|struct|interface|enum|record|union|namespace|[\w:<>,\[\]*&]+)\s+([\w]+)\s*(?:\(|\{|:|extends\b|implements\b|$)"
        ),
        "sh" | "bash" | "zsh" => re!(r"^(?:function\s+)?([\w.-]+)\s*\(\s*\)"),
        "css" | "scss" | "sass" | "less" => re!(r"^([.#][\w-]+|--[\w-]+)\s*(?:\{|,|:)"),
        "md" | "mdx" => re!(r"^#{1,6}\s+(.+?)\s*#*\s*$"),
        "toml" => re!(r"^\[\[?([\w.-]+)\]\]?"),
        _ => return None,
    })
}

pub(super) fn extract(path: &str, text: &str) -> Vec<Symbol> {
    let Some((_, ext)) = path.rsplit_once('.') else {
        return Vec::new();
    };
    let Some(regex) = pattern(&ext.to_ascii_lowercase()) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut block: Option<&str> = None;
    for (offset, line) in text.lines().enumerate() {
        let line = line.trim_start();
        if let Some(end) = block {
            if line.contains(end) {
                block = None;
            }
            continue;
        }
        let start = match ext {
            "md" | "mdx" => ["```", "~~~"]
                .into_iter()
                .find(|fence| line.starts_with(fence))
                .map(|fence| (fence, fence)),
            "py" | "pyi" => ["\"\"\"", "'''"]
                .into_iter()
                .find(|quote| line.starts_with(quote))
                .map(|quote| (quote, quote)),
            _ if line.starts_with("/*") => Some(("/*", "*/")),
            _ => None,
        };
        if let Some((start, end)) = start {
            if !line[start.len()..].contains(end) {
                block = Some(end);
            }
            continue;
        }
        if line.len() > 4096 || line.starts_with("return ") || line.starts_with("throw ") {
            continue;
        }
        let Some(captures) = regex.captures(line) else {
            continue;
        };
        let name = captures[1].trim();
        if name.is_empty() || name.len() > 160 {
            continue;
        }
        found.push(Symbol {
            name: name.to_owned(),
            line: offset + 1,
        });
        if found.len() >= 1024 {
            break;
        }
    }
    found
}

#[cfg(test)]
#[test]
fn language_declarations_keep_real_lines_and_ignore_documentation_examples() {
    for (ext, source, expected) in [
        ("rs", "pub(crate) async fn index() {}", "index"),
        ("ts", "export interface Shape {", "Shape"),
        ("tsx", "export const Menu = () => <nav/>", "Menu"),
        ("js", "export default async function build() {", "build"),
        ("go", "func (s *Server) Serve() {", "Serve"),
        ("py", "async def greet(user):", "greet"),
        ("rb", "def self.valid?", "valid?"),
        ("swift", "public struct Person {", "Person"),
        ("java", "public class Editor extends Surface {", "Editor"),
        ("sh", "refresh_ui() {", "refresh_ui"),
        ("toml", "[dependencies]", "dependencies"),
        ("css", ".primary-button {", ".primary-button"),
        ("md", "## Keyboard support", "Keyboard support"),
    ] {
        let symbols = extract(&format!("source.{ext}"), &format!("\n{source}"));
        assert_eq!(symbols.len(), 1, "{ext}");
        assert_eq!((&*symbols[0].name, symbols[0].line), (expected, 2), "{ext}");
    }
    assert!(extract("code.ts", "/*\nexport const Hidden = 1\n*/").is_empty());
    assert!(extract("help.md", "```\n# Hidden\n```").is_empty());
}
