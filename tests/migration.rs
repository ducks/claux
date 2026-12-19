use rmcp::{
    model::{CallToolRequestParams, ClientInfo},
    transport::TokioChildProcess,
    ServiceExt,
};
use std::{fs, process::Command};

#[tokio::test]
async fn preview_via_stdio_and_apply_without_overwriting() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join(".claude")).unwrap();
    fs::create_dir(root.join(".codex")).unwrap();
    fs::write(root.join(".claude/settings.json"),r#"{"permissions":{"allow":["Write"],"deny":["Bash","Read(secret-value)"],"ask":["Edit"]},"hooks":{"x":"secret-value"}}"#).unwrap();
    fs::write(
        root.join(".codex/config.toml"),
        "sandbox_mode='read-only'\n",
    )
    .unwrap();
    fs::write(
        root.join(".mcp.json"),
        r#"{"mcpServers":{"fixture":{"command":"secret-value"}}}"#,
    )
    .unwrap();
    let bin = env!("CARGO_BIN_EXE_claux");
    let mut command = tokio::process::Command::new(bin);
    command.current_dir(root).args(["migrate", "--mcp"]);
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        let client = ClientInfo::default()
            .serve(TokioChildProcess::new(command).unwrap())
            .await
            .unwrap();
        let tools = client.list_all_tools().await.unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "preview_migration");
        let result = client
            .call_tool(CallToolRequestParams::new("preview_migration"))
            .await
            .unwrap();
        let text = serde_json::to_value(result).unwrap();
        let response = text["content"][0]["text"].as_str().unwrap();
        assert!(!response.contains("secret-value"));
        let report: serde_json::Value = serde_json::from_str(response).unwrap();
        assert_eq!(report["skipped_rules"], 2);
        assert_eq!(report["can_create"], true);
        assert!(report["diff"]
            .as_str()
            .unwrap()
            .contains("+permission_mode"));
        assert!(!root.join(".claux.toml").exists());
        client.cancel().await.unwrap();
    })
    .await
    .unwrap();
    let apply = || {
        Command::new(bin)
            .current_dir(root)
            .args(["migrate", "--apply"])
            .output()
            .unwrap()
    };
    assert!(apply().status.success());
    let dest = root.join(".claux.toml");
    assert_eq!(
        fs::read_to_string(&dest).unwrap(),
        "permission_mode = \"plan\"\n[permissions]\ndeny = [\"Bash\"]\nask = [\"Edit\"]\n"
    );
    fs::write(&dest, "# mine").unwrap();
    assert!(!apply().status.success());
    assert_eq!(fs::read_to_string(dest).unwrap(), "# mine");
}
