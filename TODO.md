# rice 待办

## 一、待实施（已拍板，代码未动）

1. **会话模块落地（`DESIGN-SESSION.md` 阶段 A）**：`FileSession` 本体（JSONL 追加、`create_new` 原子创建、`open` 反向读恢复 `next_seq`、`list`、残行截断、中间坏行报错、append 默认 fsync 可关）与 `.agents/sessions/` 目录创建 + `.gitignore` 未忽略时告警。
2. **大对象路径引用（与第 1 项一起做，不单独提前）**：`Message` 侧新增「原文件 + 引用」的图片承载（当前 `Part::Image` 内嵌 base64），由会话层落盘时把 inline 换成引用，请求组装时由传输层按路径读文件编码。破坏性变更，需连同 OpenAI 线格式、`read` 读图、内核图片通道与相关测试一起改；当前代码保持内嵌 base64，等 `FileSession` 落地时同一批改。指针：`DESIGN-SESSION.md` §8.3、§九。

## 二、可选增强

3. **零额外轮次的授权执行**：现为「重入式」——工具发请求、运行收尾、宿主补答复、模型下一轮重调。若将来想省掉那一轮，需要内核提供 resume-execute 能力（宿主批准后由内核用原参数执行并按真实结果续跑）。当前明确不做，指针：`DESIGN.md` §5.3。
