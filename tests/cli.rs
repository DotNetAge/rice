//! CLI 端到端测试：验证当前工作目录的 `AGENTS.md` 被注入为 system 消息。

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn temp_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("ratom-cli-it-{}-{name}", std::process::id()))
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

async fn read_request(sock: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        let n = sock.read(&mut tmp).await.unwrap();
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
            let len = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if buf.len() >= pos + 4 + len {
                break;
            }
        }
    }
    String::from_utf8_lossy(&buf).to_string()
}

async fn spawn_mock_llm(reply: &'static str) -> (String, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let body = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{reply}\"}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n"
    );
    let handle = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let req = read_request(&mut sock).await;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        sock.write_all(resp.as_bytes()).await.unwrap();
        req
    });
    (format!("http://{addr}/v1"), handle)
}

#[tokio::test]
async fn cli_injects_cwd_agents_md_as_system_prompt() {
    let (base_url, server) = spawn_mock_llm("ok").await;

    let dir = temp_dir("agents");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("AGENTS.md"), "系统规则XYZ：回答必须包含标记\n").unwrap();

    let run_dir = dir.clone();
    let output = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_ratom"))
            .arg("你好")
            .current_dir(&run_dir)
            .env("RATOM_BASE_URL", base_url)
            .env("RATOM_MODEL", "test-model")
            .env("RATOM_API_KEY", "test-key")
            .output()
            .unwrap()
    })
    .await
    .unwrap();

    let req = server.await.unwrap();
    let _ = fs::remove_dir_all(&dir);

    assert!(
        req.contains("系统规则XYZ：回答必须包含标记"),
        "请求体应包含 AGENTS.md 内容，实际请求: {req}"
    );
    assert!(
        req.contains("\"role\":\"system\""),
        "AGENTS.md 应作为 system 消息发送，实际请求: {req}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "CLI 应正常退出: {stdout}");
    assert!(
        stdout.contains("Question: 你好"),
        "CLI 应输出英文问题行: {stdout}"
    );
    assert!(
        stdout.contains("Answer: ok"),
        "CLI 应输出英文最终回答: {stdout}"
    );
}

#[tokio::test]
async fn cli_terminal_labels_follow_lang_env() {
    let (base_url, server) = spawn_mock_llm("ok").await;
    let dir = temp_dir("lang");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let run_dir = dir.clone();
    let output = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_ratom"))
            .arg("hi")
            .current_dir(&run_dir)
            .env("RATOM_BASE_URL", base_url)
            .env("RATOM_MODEL", "test-model")
            .env("RATOM_API_KEY", "test-key")
            .env("RATOM_LANG", "zh")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let _ = server.await.unwrap();
    let _ = fs::remove_dir_all(&dir);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "CLI 应正常退出: {stdout}");
    assert!(
        stdout.contains("问题: hi"),
        "RATOM_LANG=zh 应输出中文问题行: {stdout}"
    );
    assert!(
        stdout.contains("回答: ok"),
        "RATOM_LANG=zh 应输出中文最终回答: {stdout}"
    );
}
