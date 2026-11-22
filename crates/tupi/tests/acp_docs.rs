use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

struct Mcp {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    id: u64,
}

impl Mcp {
    fn open(root: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_tupi"))
            .args(["__mcp-docs".as_ref(), root.as_os_str()])
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut mcp = Self {
            child,
            input,
            output,
            id: 0,
        };
        let init = mcp.request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "1"}
            }),
        );
        assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
        writeln!(
            mcp.input,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .unwrap();
        mcp
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        writeln!(
            self.input,
            "{}",
            json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params})
        )
        .unwrap();
        let mut line = String::new();
        assert_ne!(
            self.output.read_line(&mut line).unwrap(),
            0,
            "MCP encerrou sem responder a {method}"
        );
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], self.id);
        reply
    }

    fn call(&mut self, args: Value) -> Value {
        self.request("tools/call", json!({"name": "docs", "arguments": args}))["result"].clone()
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn project() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("ai.project.json"),
        r#"{"docs_folders":["manual"]}"#,
    )
    .unwrap();
    std::fs::create_dir(root.path().join("manual")).unwrap();
    std::fs::write(
        root.path().join("manual/guia.md"),
        "# Guia\nO unicórnio usa uma chave de latão.\n",
    )
    .unwrap();
    root
}

#[test]
fn docs_can_map_query_and_read() {
    let root = project();
    let mut mcp = Mcp::open(root.path());
    let list = mcp.request("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "docs");
    assert_eq!(
        tools[0]["inputSchema"]["properties"]["action"]["enum"],
        json!(["map", "query", "read"])
    );
    let map = mcp.call(json!({"action":"map"}));
    assert!(map.to_string().contains("manual/guia.md"));
    for _ in 0..2 {
        let query = mcp.call(json!({"action":"query","text":"latão"}));
        assert!(query.to_string().contains("manual/guia.md"));
        assert!(query.to_string().contains("chave de latão"));
    }
    let read = mcp.call(json!({"action":"read","path":"manual/guia.md","start":2,"end":2}));
    assert!(read.to_string().contains("chave de latão"));
    assert!(!root.path().join(".agents").exists());
}

#[test]
fn denies_mutation_and_external_paths() {
    let root = project();
    std::fs::write(root.path().join("secret.md"), "fora do acervo").unwrap();
    let mut mcp = Mcp::open(root.path());
    for args in [
        json!({"action":"write","path":"manual/new.md","content":"no"}),
        json!({"action":"refresh"}),
        json!({"action":"read","path":"../secret.md"}),
        json!({"action":"read","path":root.path().join("secret.md")}),
        json!({"action":"read","path":"secret.md"}),
    ] {
        assert_eq!(mcp.call(args)["isError"], true);
    }
    assert!(!root.path().join("manual/new.md").exists());
}

#[cfg(unix)]
#[test]
fn replaced_symlink_is_never_delivered() {
    let root = project();
    let other = tempfile::tempdir().unwrap();
    let outside = other.path().join("guia.md");
    std::fs::write(&outside, "# Guia\nlatão marcador-secreto\n").unwrap();
    let mut mcp = Mcp::open(root.path());
    let file = root.path().join("manual/guia.md");
    assert!(
        mcp.call(json!({"action":"query","text":"latão"}))
            .to_string()
            .contains("chave de latão")
    );
    std::fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(&outside, &file).unwrap();
    let read = mcp.call(json!({"action":"read","path":"manual/guia.md"}));
    assert_eq!(read["isError"], true);
    assert!(!read.to_string().contains("marcador-secreto"));
    std::fs::remove_file(&file).unwrap();
    std::fs::remove_dir(root.path().join("manual")).unwrap();
    std::os::unix::fs::symlink(other.path(), root.path().join("manual")).unwrap();
    let query = mcp.call(json!({"action":"query","text":"latão"}));
    assert!(!query.to_string().contains("marcador-secreto"));
}

#[cfg(unix)]
#[test]
fn replacing_a_root_ancestor_does_not_retarget_the_mcp_server() {
    let base = tempfile::tempdir().unwrap();
    let original = base.path().join("ancestor/project");
    std::fs::create_dir_all(original.join("manual")).unwrap();
    std::fs::write(
        original.join("ai.project.json"),
        r#"{"docs_folders":["manual"]}"#,
    )
    .unwrap();
    std::fs::write(original.join("manual/guia.md"), "# Guia\nlatão original\n").unwrap();
    let mut mcp = Mcp::open(&original);
    assert!(
        mcp.call(json!({"action":"read","path":"manual/guia.md"}))
            .to_string()
            .contains("latão original")
    );

    let outside = base.path().join("outside/project/manual");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("guia.md"), "# Guia\nlatão marcador-externo\n").unwrap();
    std::fs::rename(base.path().join("ancestor"), base.path().join("moved")).unwrap();
    std::os::unix::fs::symlink(base.path().join("outside"), base.path().join("ancestor")).unwrap();
    for result in [
        mcp.call(json!({"action":"read","path":"manual/guia.md"})),
        mcp.call(json!({"action":"query","text":"latão"})),
    ] {
        assert!(!result.to_string().contains("marcador-externo"));
    }
}

#[test]
fn no_documentation_folders_is_no_corpus() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("ai.project.json");
    std::fs::write(root.path().join("README.md"), "marcador-fora-do-acervo").unwrap();
    for text in [None, Some("{}"), Some(r#"{"docs_folders":[]}"#)] {
        if let Some(text) = text {
            std::fs::write(&config, text).unwrap();
        }
        let mut mcp = Mcp::open(root.path());
        let map = mcp.call(json!({"action":"map"}));
        assert!(map.to_string().contains("sem acervo"));
        assert!(!map.to_string().contains("README.md"));
        assert_eq!(config.exists(), text.is_some());
    }
}

#[test]
fn large_results_do_not_offer_a_tool_the_agent_does_not_have() {
    let root = project();
    for index in 0..5 {
        std::fs::write(
            root.path().join(format!("manual/guia-{index}.md")),
            format!("# Guia {index}\nO motor usa latão.\n"),
        )
        .unwrap();
    }
    let mut mcp = Mcp::open(root.path());
    let result = mcp.call(json!({"action":"query","text":"latão","budget_tokens":10}));
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Resposta truncada"), "{text}");
    assert!(!text.contains("peek"), "{text}");
}
