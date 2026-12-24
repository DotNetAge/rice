# rice 待办

## 一、可选增强

1. **发布名定夺**：crates.io 上 `rice` 包名已被占用（sysinfo CLI 工具，最新 3.0.0 未撤回），无法以现名发布，docs.rs badge 也就挂不了。要么定一个新发布名（如 `rice-harness` 类）走 crates.io + docs.rs，要么长期维持 git 依赖。README 的 Status 一节已按「git 引入」口径写，定名后需同步改 README.md / README.zh-CN.md 两处依赖示例。
2. **零额外轮次的授权执行**：现为「重入式」——工具发请求、运行收尾、宿主补答复、模型下一轮重调。若将来想省掉那一轮，需要内核提供 resume-execute 能力（宿主批准后由内核用原参数执行并按真实结果续跑）。当前明确不做，指针：`DESIGN.md` §5.3。
