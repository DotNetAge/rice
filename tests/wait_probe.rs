//! 诊断探针（`#[ignore]`，不进门禁）：对比 `Child::wait()` 与 `try_wait` 轮询在
//! 「多个 tokio runtime 并发/串行」下的实际行为。
//!
//! 跑法：`cargo test --test wait_probe -- --ignored --nocapture`
//!
//! 2026-12-23 macOS（12 核，仓内 tokio 版本）实测：
//!
//! | 形态 | 结果 |
//! |---|---|
//! | `Child::wait()`，8 runtime 并发 × 5 轮 | 首轮 ~500ms，其后每轮每个 worker 都是 2000ms（吃满探针上限） |
//! | `Child::wait()`，单 runtime 串行 5 次 | 2000/2002/2001/2000/2002 ms（同样吃满） |
//! | `try_wait` 轮询，同并发形态 | 183–558ms，从未吃满上限 |
//!
//! 结论：该环境下子进程退出的通知不会主动叫醒 `wait()`，只有外部定时器
//! 把它唤醒时 poll 才顺带收割一次；因此「耗时精确等于超时上限」正是这么来的。
//! 这正是 `tools::Bash` 改用 `try_wait` 轮询、读取侧加「退出标志 + 宽限期」的理由。

use std::time::{Duration, Instant};

#[test]
#[ignore = "探针，手动运行"]
fn concurrent_runtimes_wait_for_children() {
    const ROUNDS: usize = 5;
    const WORKERS: usize = 8;
    const WAIT_LIMIT: Duration = Duration::from_secs(2);

    let mut slow = 0;
    for round in 0..ROUNDS {
        let handles: Vec<_> = (0..WORKERS)
            .map(|i| {
                std::thread::spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("runtime");
                    rt.block_on(async move {
                        let mut child = tokio::process::Command::new("bash")
                            .arg("-c")
                            .arg("sleep 0.1")
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .spawn()
                            .expect("spawn");
                        let start = Instant::now();
                        let waited = tokio::time::timeout(WAIT_LIMIT, child.wait()).await;
                        (i, start.elapsed(), waited.is_ok())
                    })
                })
            })
            .collect();

        let mut worst = Duration::ZERO;
        let mut line = Vec::new();
        for h in handles {
            let (i, elapsed, ok) = h.join().expect("join");
            worst = worst.max(elapsed);
            line.push(format!(
                "w{i}={}ms/{}",
                elapsed.as_millis(),
                if ok { "ok" } else { "TIMEOUT" }
            ));
            if !ok {
                slow += 1;
            }
        }
        println!("round {round}: 最慢 wait {worst:?} | {}", line.join(" "));
    }
    println!("汇总：{ROUNDS} 轮 × {WORKERS} 并发，超时 {slow} 次");

    // 对照组：同一个 runtime 内串行 wait，不带并发。
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut serial = Vec::new();
    for _ in 0..5 {
        let ms = rt.block_on(async {
            let mut child = tokio::process::Command::new("bash")
                .arg("-c")
                .arg("sleep 0.1")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let start = Instant::now();
            // 带保护：若 wait 永不返回，这里被 timeout 收割，探针不会挂死。
            let ok = tokio::time::timeout(Duration::from_secs(2), child.wait())
                .await
                .is_ok();
            format!(
                "{}ms/{}",
                start.elapsed().as_millis(),
                if ok { "ok" } else { "TIMEOUT" }
            )
        });
        serial.push(ms);
    }
    println!("对照（单 runtime 串行 5 次）: {serial:?} ms");

    // 探针只输出结论，不做断言：它的价值是记录现象，不是当门禁。
}

/// 同一并发形态下改用 `try_wait` 轮询：不依赖任何事件投递。
#[test]
#[ignore = "探针，手动运行"]
fn concurrent_runtimes_poll_children() {
    const ROUNDS: usize = 5;
    const WORKERS: usize = 8;
    const LIMIT: Duration = Duration::from_secs(2);

    for round in 0..ROUNDS {
        let handles: Vec<_> = (0..WORKERS)
            .map(|i| {
                std::thread::spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("runtime");
                    rt.block_on(async move {
                        let mut child = tokio::process::Command::new("bash")
                            .arg("-c")
                            .arg("sleep 0.1")
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .spawn()
                            .expect("spawn");
                        let start = Instant::now();
                        let mut delay = Duration::from_millis(5);
                        while start.elapsed() < LIMIT {
                            if let Ok(Some(_)) = child.try_wait() {
                                break;
                            }
                            tokio::time::sleep(delay).await;
                            delay = (delay * 2).min(Duration::from_millis(50));
                        }
                        (i, start.elapsed())
                    })
                })
            })
            .collect();

        let mut line = Vec::new();
        let mut worst = Duration::ZERO;
        for h in handles {
            let (i, elapsed) = h.join().expect("join");
            worst = worst.max(elapsed);
            line.push(format!("w{i}={}ms", elapsed.as_millis()));
        }
        println!("poll round {round}: 最慢 {worst:?} | {}", line.join(" "));
    }
}
