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

/// 构造指向本地 mock 的 CLI 命令，并清掉可能泄漏的两个新环境变量。
fn mock_cli(dir: &PathBuf, base_url: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ratom"));
    cmd.current_dir(dir)
        .env("RATOM_BASE_URL", base_url)
        .env("RATOM_MODEL", "test-model")
        .env("RATOM_API_KEY", "test-key")
        .env_remove("RATOM_THINKING")
        .env_remove("RATOM_MAX_TOKENS")
        .env_remove("RATOM_EXTRA_JSON");
    cmd
}

#[tokio::test]
async fn cli_max_tokens_env_and_thinking_off_reach_request_body() {
    let (base_url, server) = spawn_mock_llm("ok").await;
    let dir = temp_dir("params");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let run_dir = dir.clone();
    let output = tokio::task::spawn_blocking(move || {
        mock_cli(&run_dir, &base_url)
            .arg("hi")
            .env("RATOM_THINKING", "0")
            .env("RATOM_MAX_TOKENS", "32")
            .output()
            .unwrap()
    })
    .await
    .unwrap();

    let req = server.await.unwrap();
    let _ = fs::remove_dir_all(&dir);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "CLI 应正常退出: {stdout}");
    assert!(
        req.contains("\"max_tokens\":32"),
        "RATOM_MAX_TOKENS=32 应进入请求体: {req}"
    );
    assert!(
        !req.contains("enable_thinking"),
        "RATOM_THINKING=0 时不得发送 enable_thinking: {req}"
    );
}

#[tokio::test]
async fn cli_invalid_max_tokens_is_treated_as_unset() {
    let (base_url, server) = spawn_mock_llm("ok").await;
    let dir = temp_dir("params-bad");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let run_dir = dir.clone();
    let output = tokio::task::spawn_blocking(move || {
        mock_cli(&run_dir, &base_url)
            .arg("hi")
            .env("RATOM_MAX_TOKENS", "abc")
            .output()
            .unwrap()
    })
    .await
    .unwrap();

    let req = server.await.unwrap();
    let _ = fs::remove_dir_all(&dir);

    assert!(output.status.success());
    assert!(
        !req.contains("max_tokens"),
        "非法 RATOM_MAX_TOKENS 应视为未设置、不发送该键: {req}"
    );
}

#[tokio::test]
async fn cli_file_option_inlines_utf8_text_into_question() {
    let (base_url, server) = spawn_mock_llm("ok").await;
    let dir = temp_dir("file");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let md = dir.join("notes.md");
    fs::write(&md, "UNIQUE_FILE_MARKER_42 这是一份测试文本。").unwrap();

    let run_dir = dir.clone();
    let md_arg = md.clone();
    let output = tokio::task::spawn_blocking(move || {
        mock_cli(&run_dir, &base_url)
            .arg("-f")
            .arg(&md_arg)
            .arg("总结一下")
            .output()
            .unwrap()
    })
    .await
    .unwrap();

    let req = server.await.unwrap();
    let _ = fs::remove_dir_all(&dir);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "CLI 应正常退出: {stdout}");
    assert!(
        req.contains("UNIQUE_FILE_MARKER_42"),
        "-f 文件内容应内联进请求: {req}"
    );
    assert!(req.contains("[file:"), "内联块应带文件边界标记: {req}");
    assert!(req.contains("总结一下"), "位置参数问题文本仍应保留: {req}");
}

#[tokio::test]
async fn cli_image_option_attaches_data_url() {
    let (base_url, server) = spawn_mock_llm("ok").await;
    let dir = temp_dir("image");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    // 库按扩展名推断 MIME 并直接 base64 编码字节，不做图片解码。
    let png = dir.join("shot.png");
    fs::write(&png, [0x89u8, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]).unwrap();

    let run_dir = dir.clone();
    let png_arg = png.clone();
    let output = tokio::task::spawn_blocking(move || {
        mock_cli(&run_dir, &base_url)
            .arg("-i")
            .arg(&png_arg)
            .arg("什么颜色")
            .output()
            .unwrap()
    })
    .await
    .unwrap();

    let req = server.await.unwrap();
    let _ = fs::remove_dir_all(&dir);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "CLI 应正常退出: {stdout}");
    assert!(
        req.contains("\"image_url\""),
        "-i 应把图片作为 image_url 内容段发送: {req}"
    );
    assert!(
        req.contains("data:image/png;base64,"),
        "应使用 png data URL: {req}"
    );
}

#[tokio::test]
async fn cli_non_utf8_file_exits_one_with_guidance() {
    let dir = temp_dir("file-bad-utf8");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("blob.bin");
    fs::write(&bin, [0xffu8, 0xfe, 0x00, 0x80]).unwrap();

    let run_dir = dir.clone();
    let bin_arg = bin.clone();
    let output = tokio::task::spawn_blocking(move || {
        // 即使端点不可达，文件校验也必须在发起网络请求前失败退出。
        mock_cli(&run_dir, "http://127.0.0.1:1/v1")
            .arg("-f")
            .arg(&bin_arg)
            .arg("hi")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let _ = fs::remove_dir_all(&dir);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("UTF-8") && stderr.contains("-i/--image"),
        "非 UTF-8 应报错并指引 -i/--image: {stderr}"
    );
}

#[tokio::test]
async fn cli_extra_json_flattens_vendor_key_into_request_body() {
    let (base_url, server) = spawn_mock_llm("ok").await;
    let dir = temp_dir("extra-ok");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let run_dir = dir.clone();
    let output = tokio::task::spawn_blocking(move || {
        mock_cli(&run_dir, &base_url)
            .arg("hi")
            .env("RATOM_THINKING", "0")
            .env("RATOM_EXTRA_JSON", r#"{"think":false,"keep_alive":"5m"}"#)
            .output()
            .unwrap()
    })
    .await
    .unwrap();

    let req = server.await.unwrap();
    let _ = fs::remove_dir_all(&dir);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "CLI 应正常退出: {stdout}");
    // 平铺在顶层，且不是嵌套在 extra 对象里。
    assert!(
        req.contains("\"think\":false"),
        "RATOM_EXTRA_JSON 的 think 应平铺进请求体: {req}"
    );
    assert!(
        req.contains("\"keep_alive\":\"5m\""),
        "keep_alive 应平铺进请求体: {req}"
    );
    assert!(!req.contains("\"extra\""), "不得出现嵌套 extra 键: {req}");
    // RATOM_THINKING=0 仍然只是省略 enable_thinking，不发 false。
    assert!(
        !req.contains("enable_thinking"),
        "RATOM_THINKING=0 不应发送 enable_thinking: {req}"
    );
}

#[tokio::test]
async fn cli_extra_json_invalid_json_exits_one_with_guidance() {
    let dir = temp_dir("extra-bad-json");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let run_dir = dir.clone();
    let output = tokio::task::spawn_blocking(move || {
        mock_cli(&run_dir, "http://127.0.0.1:1/v1")
            .arg("hi")
            .env("RATOM_EXTRA_JSON", "{not-json")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let _ = fs::remove_dir_all(&dir);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("RATOM_EXTRA_JSON") && stderr.contains("reasoning_effort"),
        "非法 JSON 应 exit 1 并给出 reasoning_effort 示例: {stderr}"
    );
}

#[tokio::test]
async fn cli_extra_json_non_object_exits_one() {
    let dir = temp_dir("extra-array");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let run_dir = dir.clone();
    let output = tokio::task::spawn_blocking(move || {
        mock_cli(&run_dir, "http://127.0.0.1:1/v1")
            .arg("hi")
            .env("RATOM_EXTRA_JSON", "[1,2,3]")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let _ = fs::remove_dir_all(&dir);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("JSON 对象"),
        "数组应被拒绝并说明必须是对象: {stderr}"
    );
}

#[tokio::test]
async fn cli_extra_json_empty_object_exits_one() {
    let dir = temp_dir("extra-empty");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let run_dir = dir.clone();
    let output = tokio::task::spawn_blocking(move || {
        mock_cli(&run_dir, "http://127.0.0.1:1/v1")
            .arg("hi")
            .env("RATOM_EXTRA_JSON", "{}")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let _ = fs::remove_dir_all(&dir);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("空对象") && stderr.contains("reasoning_effort"),
        "空对象应 exit 1 并给出 reasoning_effort 示例: {stderr}"
    );
}

#[tokio::test]
async fn cli_extra_json_reserved_key_exits_one() {
    let dir = temp_dir("extra-reserved");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let run_dir = dir.clone();
    let output = tokio::task::spawn_blocking(move || {
        mock_cli(&run_dir, "http://127.0.0.1:1/v1")
            .arg("hi")
            .env("RATOM_EXTRA_JSON", r#"{"model":"evil"}"#)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let _ = fs::remove_dir_all(&dir);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("保留键") && stderr.contains("model"),
        "保留键 model 应被拒绝并点名: {stderr}"
    );
}
