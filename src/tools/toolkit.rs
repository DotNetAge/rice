//! `Toolkit`：把「注册哪些工具 + 每个工具要哪个依赖 + 用哪个类型键注入」收进一处。
//!
//! 内部固定用 `Arc<dyn Trait>` 键注入，键与工具读取时的类型永远一致；未提供的依赖按
//! 缺省降级（不报错、不 panic）。`Toolkit` 是便利层不是强制层：不用它，手写 `.tool()` +
//! `.value()` 一样工作。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::agent::Agent;

use super::Bash;
use super::ask_user::AskUserTool;

use super::file::{EditTool, GlobTool, GrepTool, LsTool, ReadTool, WriteTool};
use super::limits::FileLimits;
use super::path::WorkDir;
use super::state::{FileState, PermissionPolicy, TaskStore};
use super::task::{TaskListTool, TaskWriteTool};

/// 工具集预设：决定默认注册哪些工具。
///
/// 预设只是注册便利，不是运行时约束；宿主仍可逐类增删。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    /// `bash` `read` `write` `edit`：小模型、只做代码编辑。
    Minimal,
    /// Minimal + `ls` `grep` `glob`：通用编码 Agent（默认）。
    Standard,
    /// Standard + `task_write` `task_list` `ask_user` + `skill`；
    /// native 下未注入 registry 时自动按社区约定发现 `.agents/skills` → `~/.agents/skills`，
    /// 宿主注入的 registry 优先；wasm 下仅在注入 registry 时注册 `skill`。
    Full,
}

/// 工具集装配器：注册、绑定、注入一体。
pub struct Toolkit {
    workdir: WorkDir,
    limits: FileLimits,
    file_state: Option<Arc<dyn FileState>>,
    policy: Option<Arc<dyn PermissionPolicy>>,
    tasks: Option<Arc<dyn TaskStore>>,
    skills: Option<Arc<dyn crate::skill::SkillRegistry>>,
    preset: Preset,
    bash_timeout: Option<Duration>,
    bash_envs: Vec<(String, String)>,
}

impl Toolkit {
    /// 以 `workdir` 为基准目录创建装配器（默认 [`Preset::Standard`]）。
    pub fn new(workdir: impl AsRef<Path>) -> Self {
        Self {
            workdir: WorkDir::new(workdir),
            limits: FileLimits::default(),
            file_state: None,
            policy: None,
            tasks: None,
            skills: None,
            preset: Preset::Standard,
            bash_timeout: None,
            bash_envs: Vec::new(),
        }
    }

    /// 注入读前写状态（`Arc<dyn FileState>` 类型键）；不注入则不做读前写校验。
    #[must_use]
    pub fn file_state(mut self, state: Arc<dyn FileState>) -> Self {
        self.file_state = Some(state);
        self
    }

    /// 注入授权策略（`Arc<dyn PermissionPolicy>` 类型键）；不注入则越界写入直接报配置缺失。
    #[must_use]
    pub fn policy(mut self, policy: Arc<dyn PermissionPolicy>) -> Self {
        self.policy = Some(policy);
        self
    }

    /// 注入任务清单存储（`Arc<dyn TaskStore>` 类型键）；不注入则任务类工具按缺省降级。
    #[must_use]
    pub fn tasks(mut self, store: Arc<dyn TaskStore>) -> Self {
        self.tasks = Some(store);
        self
    }

    /// 注入技能注册表（构造期绑定，覆盖 `Preset::Full` 的默认文件系统发现）。
    #[must_use]
    pub fn skills(mut self, registry: Arc<dyn crate::skill::SkillRegistry>) -> Self {
        self.skills = Some(registry);
        self
    }

    /// 注册技能工具（构造期绑定注册表）。
    #[must_use]
    pub fn skill_tool(
        &self,
        agent: Agent,
        registry: Arc<dyn crate::skill::SkillRegistry>,
    ) -> Agent {
        agent.tool(crate::skill::SkillTool::new(registry))
    }

    /// 选择预设。
    #[must_use]
    pub fn preset(mut self, preset: Preset) -> Self {
        self.preset = preset;
        self
    }

    /// 覆盖文件工具的上限配置（含 `image_reading`）。
    #[must_use]
    pub fn with_limits(mut self, limits: FileLimits) -> Self {
        self.limits = limits;
        self
    }

    /// 开启/关闭 `read` 读图（默认关闭）。
    #[must_use]
    pub fn with_image_reading(mut self, on: bool) -> Self {
        self.limits = self.limits.with_image_reading(on);
        self
    }

    /// 设置 `bash` 的构造器超时（缺省 120s，最终受 300s 上限截顶）。
    #[must_use]
    pub fn bash_timeout(mut self, timeout: Duration) -> Self {
        self.bash_timeout = Some(timeout);
        self
    }

    /// 追加/覆盖 `bash` 子进程环境变量。
    #[must_use]
    pub fn bash_env<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        for (k, v) in vars {
            self.bash_envs.push((k.into(), v.into()));
        }
        self
    }

    /// 基准目录（规范化后的绝对路径）。
    pub fn workdir(&self) -> &Path {
        self.workdir.root()
    }

    /// 注册任务类工具（`task_write` + `task_list`，共享上下文里注入的同一个 `TaskStore`）。
    ///
    /// 便于在 [`Toolkit::install`] 之外逐类追加；`Preset::Full` 已包含这两个工具。
    pub fn task_tools(&self, agent: Agent) -> Agent {
        agent.tool(TaskWriteTool::new()).tool(TaskListTool::new())
    }

    /// 技能注册表：宿主注入优先，否则 native 下使用默认文件系统发现。
    fn resolve_skills(&self, root: &Path) -> Option<Arc<dyn crate::skill::SkillRegistry>> {
        if let Some(registry) = &self.skills {
            return Some(Arc::clone(registry));
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            Some(Arc::new(crate::skill::fs::FsSkillRegistry::new(root)))
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = root;
            None
        }
    }

    /// 把工具注册到 `Agent` 并注入依赖，返回装配好的 `Agent`。
    pub fn install(self, mut agent: Agent) -> Agent {
        let root = self.workdir.root().to_path_buf();
        let limits = self.limits.clone();

        // 依赖注入：固定用 Arc<dyn Trait> 键
        if let Some(state) = &self.file_state {
            agent = agent.value(Arc::clone(state));
        }
        if let Some(policy) = &self.policy {
            agent = agent.value(Arc::clone(policy));
        }
        if let Some(tasks) = &self.tasks {
            agent = agent.value(Arc::clone(tasks));
        }

        // bash 始终注册（Toolkit 是 native 装配器）
        let mut bash = Bash::new()
            .work_dir(&root)
            .minimal(self.preset == Preset::Minimal);
        if let Some(timeout) = self.bash_timeout {
            bash = bash.timeout(timeout);
        }
        if !self.bash_envs.is_empty() {
            bash = bash.with_env(self.bash_envs.clone());
        }
        agent = agent.tool(bash);

        // 文件类：Minimal = read/write/edit；Standard/Full 再加 ls/grep/glob
        agent = agent
            .tool(ReadTool::new(&root).with_limits(limits.clone()))
            .tool(WriteTool::new(&root).with_limits(limits.clone()))
            .tool(EditTool::new(&root).with_limits(limits.clone()));
        if self.preset != Preset::Minimal {
            agent = agent
                .tool(LsTool::new(&root).with_limits(limits.clone()))
                .tool(GrepTool::new(&root).with_limits(limits.clone()))
                .tool(GlobTool::new(&root).with_limits(limits.clone()));
        }
        if self.preset == Preset::Full {
            agent = self.task_tools(agent).tool(AskUserTool::new());
            if let Some(registry) = self.resolve_skills(&root) {
                agent = agent.tool(crate::skill::SkillTool::new(registry));
            }
        }
        agent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::RunCx;
    use crate::error::LlmError;
    use crate::llm::{ChatRequest, Chunk, Llm, LlmStream};
    use crate::message::ToolSpec;
    use crate::tools::memory::MemoryFileState;
    use crate::tools::state::{ApprovalDecision, FileState};
    use crate::tools::test_support::temp_dir;
    use serde_json::Value;
    use std::sync::Mutex;

    struct AllowAll;
    impl PermissionPolicy for AllowAll {
        fn decide(&self, _tool: &str, _args: &Value) -> ApprovalDecision {
            ApprovalDecision::Allow
        }
    }

    /// 只记录本轮工具清单（名称 + 描述）、直接给出终局回答的假模型。
    struct Recorder {
        seen: Arc<Mutex<Vec<Vec<ToolSpec>>>>,
        task_store_seen: Arc<Mutex<bool>>,
    }

    #[async_trait::async_trait]
    impl Llm for Recorder {
        async fn stream(&self, cx: &RunCx, req: ChatRequest) -> Result<LlmStream, LlmError> {
            self.seen.lock().unwrap().push(req.tools.clone());
            *self.task_store_seen.lock().unwrap() = cx.get::<Arc<dyn TaskStore>>().is_some();
            let chunks = vec![
                Ok(Chunk::Content("done".into())),
                Ok(Chunk::Done {
                    finish_reason: "stop".into(),
                    usage: None,
                }),
            ];
            Ok(Box::pin(futures::stream::iter(chunks)))
        }
    }

    async fn specs_for(preset: Preset) -> Vec<ToolSpec> {
        specs_for_lang(preset, crate::lang::Lang::En).await
    }

    async fn specs_for_lang(preset: Preset, lang: crate::lang::Lang) -> Vec<ToolSpec> {
        let dir = temp_dir(&format!("toolkit-{preset:?}-{lang:?}"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let llm = Recorder {
            seen: seen.clone(),
            task_store_seen: Arc::new(Mutex::new(false)),
        };
        let agent = Toolkit::new(&dir)
            .file_state(Arc::new(MemoryFileState::new()) as Arc<dyn FileState>)
            .policy(Arc::new(AllowAll))
            .preset(preset)
            .install(add_lang(crate::agent::Agent::ask("hi").llm(llm), lang));
        let _ = agent.run().await;
        let specs = seen.lock().unwrap().first().cloned().unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        specs
    }

    #[tokio::test]
    async fn minimal_preset_registers_bash_read_write_edit_only() {
        let mut names: Vec<String> = specs_for(Preset::Minimal)
            .await
            .into_iter()
            .map(|s| s.name)
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec!["bash", "edit", "read", "write"],
            "Minimal 只注册 4 个工具"
        );
    }

    #[tokio::test]
    async fn standard_preset_adds_ls_grep_glob() {
        let mut names: Vec<String> = specs_for(Preset::Standard)
            .await
            .into_iter()
            .map(|s| s.name)
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec!["bash", "edit", "glob", "grep", "ls", "read", "write"],
            "Standard 注册 bash + 6 个文件工具"
        );
    }

    #[tokio::test]
    async fn full_preset_registers_eleven_tools_including_skill() {
        let mut names: Vec<String> = specs_for(Preset::Full)
            .await
            .into_iter()
            .map(|s| s.name)
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "ask_user",
                "bash",
                "edit",
                "glob",
                "grep",
                "ls",
                "read",
                "skill",
                "task_list",
                "task_write",
                "write"
            ],
            "Full 注册 Standard + task_write/task_list/ask_user + skill"
        );
        let standard = specs_for(Preset::Standard).await;
        assert_eq!(
            standard.len(),
            7,
            "Standard 不受 Full 影响，仍为 bash + 6 个文件工具"
        );
    }

    #[tokio::test]
    async fn bash_description_names_only_registered_tools() {
        let minimal = specs_for(Preset::Minimal).await;
        let bash_min = minimal.iter().find(|s| s.name == "bash").unwrap();
        assert!(
            !bash_min.description.contains("grep") && !bash_min.description.contains("glob"),
            "Minimal 没有 grep/glob，bash 描述不得点名它们: {}",
            bash_min.description
        );
        let standard = specs_for(Preset::Standard).await;
        let bash_std = standard.iter().find(|s| s.name == "bash").unwrap();
        assert!(
            bash_std.description.contains("grep"),
            "Standard 可以点名 grep"
        );
    }

    #[tokio::test]
    async fn every_spec_description_stays_within_budget() {
        let specs = specs_for(Preset::Standard).await;
        for spec in &specs {
            assert!(
                spec.description.chars().count() <= 1200,
                "{} 的描述超过 1200 字符预算",
                spec.name
            );
        }
        let total: usize = specs
            .iter()
            .map(|s| s.description.chars().count() + s.parameters.to_string().chars().count())
            .sum();
        assert!(total < 12000, "全量 specs 序列化体积过大: {total} 字符");
    }

    #[test]
    fn workdir_and_limits_are_applied() {
        let dir = temp_dir("toolkit-limits");
        let tk = Toolkit::new(&dir)
            .with_image_reading(true)
            .bash_timeout(Duration::from_secs(5))
            .bash_env([("A", "1")]);
        assert!(tk.limits.image_reading);
        assert_eq!(tk.bash_timeout, Some(Duration::from_secs(5)));
        assert_eq!(tk.bash_envs.len(), 1);
        assert_eq!(tk.workdir(), std::fs::canonicalize(&dir).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn tasks_store_is_injected_under_dyn_task_store_key() {
        use crate::tools::memory::MemoryTaskStore;
        use crate::tools::state::TaskStore;
        let dir = temp_dir("toolkit-tasks");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let task_seen = Arc::new(Mutex::new(false));
        let llm = Recorder {
            seen: seen.clone(),
            task_store_seen: task_seen.clone(),
        };
        let _ = Toolkit::new(&dir)
            .tasks(Arc::new(MemoryTaskStore::new()) as Arc<dyn TaskStore>)
            .install(crate::agent::Agent::ask("hi").llm(llm))
            .run()
            .await;
        assert!(
            *task_seen.lock().unwrap(),
            "tasks() 必须以 Arc<dyn TaskStore> 键注入"
        );

        let seen = Arc::new(Mutex::new(Vec::new()));
        let task_seen = Arc::new(Mutex::new(false));
        let llm = Recorder {
            seen,
            task_store_seen: task_seen.clone(),
        };
        let _ = Toolkit::new(&dir)
            .install(crate::agent::Agent::ask("hi").llm(llm))
            .run()
            .await;
        assert!(!*task_seen.lock().unwrap(), "未提供 TaskStore 时不注入");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn task_tools_registers_both_and_installs_do_not_duplicate() {
        let dir = temp_dir("toolkit-task-tools");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let llm = Recorder {
            seen: seen.clone(),
            task_store_seen: Arc::new(Mutex::new(false)),
        };
        // install 负责注册与注入；task_tools 是可单独调用的逐类注册方法
        let agent = Toolkit::new(&dir)
            .preset(Preset::Minimal)
            .install(crate::agent::Agent::ask("hi").llm(llm));
        let agent = Toolkit::new(&dir).task_tools(agent);
        let _ = agent.run().await;
        let mut names: Vec<String> = seen.lock().unwrap()[0]
            .iter()
            .map(|s| s.name.clone())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec!["bash", "edit", "read", "task_list", "task_write", "write"],
            "Minimal + task_tools() 注册 4 个基础工具加两个任务工具"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_full_preset_spec_description_stays_within_budget() {
        let dir = temp_dir("toolkit-full-budget");
        let tk = Toolkit::new(&dir).preset(Preset::Full);
        // 只检查描述长度：通过 install 后的 specs
        let seen = Arc::new(Mutex::new(Vec::new()));
        let llm = Recorder {
            seen: seen.clone(),
            task_store_seen: Arc::new(Mutex::new(false)),
        };
        let agent = tk.install(crate::agent::Agent::ask("hi").llm(llm));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let _ = agent.run().await;
        });
        let specs = seen.lock().unwrap()[0].clone();
        let mut total = 0usize;
        let mut names: Vec<String> = Vec::new();
        for spec in &specs {
            assert!(
                spec.description.chars().count() <= 1200,
                "{} 的描述超过 1200 字符预算",
                spec.name
            );
            total += spec.description.chars().count() + spec.parameters.to_string().chars().count();
            names.push(spec.name.clone());
        }
        assert_eq!(names.len(), 11, "Full 应注册 11 个工具");
        assert!(
            total < 15000,
            "Full 全量 specs 序列化体积过大: {total} 字符（11 个工具）"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_preset_auto_discovers_skills_and_host_registry_overrides() {
        use crate::skill::{SkillDoc, SkillRegistry, SkillSummary};

        struct Custom;
        impl SkillRegistry for Custom {
            fn get(&self, name: &str) -> Result<Option<SkillDoc>, crate::error::BoxError> {
                Ok((name == "custom").then(|| SkillDoc {
                    name: "custom".into(),
                    instructions: "# 宿主自定义".into(),
                    ..Default::default()
                }))
            }
            fn catalog(&self) -> Vec<SkillSummary> {
                vec![SkillSummary {
                    name: "custom".into(),
                    description: "宿主提供".into(),
                }]
            }
        }

        let dir = temp_dir("toolkit-skill-discovery");
        let skill_dir = dir.join(".agents/skills/demo");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(skill_dir.join("SKILL.md"), "---\n---\n# 默认发现").unwrap();

        let auto = Toolkit::new(&dir).preset(Preset::Full);
        let reg = auto.resolve_skills(&dir).unwrap();
        assert_eq!(reg.get("demo").unwrap().unwrap().instructions, "# 默认发现");

        let overridden = Toolkit::new(&dir)
            .preset(Preset::Full)
            .skills(Arc::new(Custom));
        let reg = overridden.resolve_skills(&dir).unwrap();
        assert!(reg.get("demo").unwrap().is_none());
        assert_eq!(
            reg.get("custom").unwrap().unwrap().instructions,
            "# 宿主自定义"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn add_lang(agent: crate::agent::Agent, lang: crate::lang::Lang) -> crate::agent::Agent {
        match lang {
            crate::lang::Lang::Zh => agent.use_zh(),
            crate::lang::Lang::En => agent,
        }
    }

    fn has_cjk(s: &str) -> bool {
        s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
    }

    fn collect_desc(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(map) => {
                for (k, val) in map {
                    if k == "description" {
                        if let Value::String(s) = val {
                            out.push(s.clone());
                        }
                    } else {
                        collect_desc(val, out);
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|x| collect_desc(x, out)),
            _ => {}
        }
    }

    const ZH_PACK_FORBIDDEN: [&str; 5] = [
        "Tool failed",
        "Next I should",
        "Cause: ",
        "(Recommended)",
        "not registered",
    ];

    /// 两套 pack 齐全：En 无 CJK，Zh 必为中文且不含固定英文短语。
    #[tokio::test]
    async fn lang_packs_are_complete_and_never_mixed() {
        for preset in [Preset::Minimal, Preset::Standard, Preset::Full] {
            let en = specs_for_lang(preset, crate::lang::Lang::En).await;
            let zh = specs_for_lang(preset, crate::lang::Lang::Zh).await;
            assert_eq!(en.len(), zh.len(), "{preset:?} 两套语言工具数应一致");
            for (e, z) in en.iter().zip(zh.iter()) {
                assert_eq!(e.name, z.name);
                assert!(!has_cjk(&e.description), "En 描述含中文: {}", e.description);
                assert!(
                    has_cjk(&z.description),
                    "Zh 描述应为中文: {}",
                    z.description
                );

                let mut en_desc = Vec::new();
                let mut zh_desc = Vec::new();
                collect_desc(&e.parameters, &mut en_desc);
                collect_desc(&z.parameters, &mut zh_desc);
                assert_eq!(
                    en_desc.len(),
                    zh_desc.len(),
                    "{} 两套 schema 的描述条数应一致",
                    e.name
                );
                for (ed, zd) in en_desc.iter().zip(zh_desc.iter()) {
                    assert!(!has_cjk(ed), "{} 的 En schema 描述含中文: {ed}", e.name);
                    assert!(has_cjk(zd), "{} 的 Zh schema 描述应为中文: {zd}", e.name);
                    assert!(
                        !ZH_PACK_FORBIDDEN.iter().any(|p| zd.contains(p)),
                        "{} 的 Zh schema 描述混入英文短语: {zd}",
                        e.name
                    );
                }
                assert!(
                    !ZH_PACK_FORBIDDEN.iter().any(|p| z.description.contains(p)),
                    "{} 的 Zh 描述混入英文短语: {}",
                    e.name,
                    z.description
                );
            }
        }
    }
}
