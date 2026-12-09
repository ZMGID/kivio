use crate::scheduled_tasks::types::ScheduleRule;

use super::types::{BotTemplate, BotTemplateCategory, BotTemplateSchedule, BotTemplateSkill};

const SKILL_TASK_ORGANIZER: &str = r#"---
name: task-organizer
description: 拆解日常复杂交代、整理资料并在跨轮次承诺时建立清晰可验收的事项卡片。
---

# 日常事务拆解与跟进规范

1. 能在一轮内直接做完的小事（查资料、写脚本、整理文本、生成亮色 HTML 看板）当场直接完成并交付结果。
2. 跨步骤、跨天或需要主人拍板的事项，使用 `bot_items`（`action="save"`）建立事项卡片，写明简短清晰的 `done_means`（完成标准）。
3. 遇到关键分叉需要主人决定时，把事项置为 `needs_you` 并给出不超过 3 个清晰可点选的选项（推荐项放第一位）。
"#;

const SKILL_BRIEF_DASHBOARD: &str = r#"---
name: brief-dashboard
description: 搜集并提炼高信噪比简报，优先使用亮色主题 HTML 信息卡片直观呈现重点。
---

# 每日简报与看板规范

1. 先按优先级筛掉无实质变化的噪音，只保留真正值得关注的变化、数字与结论（每条控制在 1-2 句）。
2. 需要可视化展示时，优先用 `html_render` 输出**浅色/亮色背景主题**（跟随或显式采用明亮干净的卡片配色，绝不用暗黑深色底）的结构化看板。
3. 每条重要结论附上可核验的来源链接或本地文件路径。
"#;

const SKILL_PR_REVIEW_CHECKLIST: &str = r#"---
name: pr-review-checklist
description: 代码变更与 PR 审查清单：聚焦真实缺陷、并发竞态、权限边界与缺失测试。
---

# 代码审查规范

1. 只报告真实会导致故障、数据损坏、竞态、性能退化或越权的问题，不刷纯命名/排版意见。
2. 每条发现必须指明精确的文件路径与行号、触发条件以及最小修复方向。
3. 检查关键失败路径、重试与重开恢复是否有测试覆盖；未经主人同意，不直接向远端 PR 发表公开评论或合并分支。
"#;

const SKILL_BUG_REPRODUCTION: &str = r#"---
name: bug-reproduction
description: 在隔离工作树中最小化复现缺陷、定位根因，并在主人确认修复方案后再改动代码。
---

# Bug 复现与定位规范

1. 涉及已登记项目代码库时，优先通过 `delegate_task`（指定 `workspace_strategy: {"kind": "worktree"}`）在独立工作树中复现与调查，保持主分支干净。
2. 先给出：最小复现步骤、期望结果 vs 实际结果、根因所在文件与行号。
3. 在事项卡片或对话中向主人汇报根因与修复方案，获得确认后再实施修复并补齐回归测试。
"#;

const SKILL_STATUS_BRIEF: &str = r#"---
name: status-brief
description: 从已完成事项、近期对话与代码提交中提炼简洁清晰的周报、站会纪要与下步计划。
---

# 周报与纪要整理规范

1. 按「已完成交付」「进行中与阻塞」「下一周期计划」三段组织，先写结果与影响，不堆砌流水账。
2. 引用具体事项编号（`#N`）、提交或数据指标，保持客观精炼，方便主人直接复制发送。
"#;

const SKILL_DATA_CHARTING: &str = r#"---
name: data-charting
description: 使用 Python（pandas / matplotlib）完成严谨的数据清洗、统计计算与浅色高可读图表输出。
---

# 数据统计与图表分析规范

1. 涉及统计、聚合、回归或制图时，优先编写并运行 Python 脚本（`pandas` / `matplotlib`）计算精确结果，绝不心算估算数据。
2. 生成图表统一采用**浅色明亮背景**、清晰中文字体与柔和对比色盘，保存高分辨率 PNG 后结合结论向主人汇报。
"#;

pub fn builtin_templates() -> Vec<BotTemplate> {
    vec![
        BotTemplate {
            id: "daily-assistant".to_string(),
            category: BotTemplateCategory::Daily,
            name: "日常全能助理".to_string(),
            line: "随叫随到的个人数字员工：查资料、整文档、写脚本、画亮色看板与跨天跟进。".to_string(),
            purpose: "负责处理主人的日常综合事务：检索信息、整理本地资料、运行小脚本、制作可视化亮色看板，并把跨天待办纳入事项看板持续跟进。".to_string(),
            watches: "主人日常交代的各类任务、资料目录与跨天待办事项".to_string(),
            does: "短平快任务当场直接完成；跨步骤或跨天事项建卡跟踪，遇到分叉整理清晰选项请主人拍板。".to_string(),
            reports: "在本主对话直接交付结果，重要节点同步更新右侧事项看板".to_string(),
            first_chat: "简短打招呼，询问你最近最常处理或最想先交出去的一类日常事务，当场接手第一件小事并写好 SOUL.md。".to_string(),
            mascot: "seahorse".to_string(),
            color: "#1d6bf0".to_string(),
            examples: vec![
                "已把这三份报价单汇总成对比表，并标出了交期与单价异常项。".to_string(),
                "事项 #3「整理季度复盘材料」已就绪，差最后一步确认口径，点右侧卡片即可拍板。".to_string(),
            ],
            skills: vec![BotTemplateSkill {
                id: "task-organizer".to_string(),
                name: "task-organizer".to_string(),
                line: "复杂事务拆解、完成标准定义与结构化请示规范".to_string(),
                markdown: SKILL_TASK_ORGANIZER,
            }],
            schedules: vec![],
        },
        BotTemplate {
            id: "morning-brief".to_string(),
            category: BotTemplateCategory::Daily,
            name: "每日简报与看板".to_string(),
            line: "定时搜集你关心的资讯、行业动态或项目进展，生成清爽亮色 HTML 简报卡。".to_string(),
            purpose: "按主人关注的主题或信息源定期搜集最新动态，过滤重复噪音，用亮色 HTML 卡片输出高信噪比简报。".to_string(),
            watches: "主人指定的关注主题、网站资讯源或本地项目进展".to_string(),
            does: "提炼关键变化、核心数据与原文出处，生成一目了然的亮色简报看板。".to_string(),
            reports: "在本主对话发布简报看板（默认预置工作日 09:00 定时任务，确认后开启）".to_string(),
            first_chat: "询问你最想追踪的 1-2 个主题或信息源，立刻试出第一期简报样板，再确认是否开启每日定时推送。".to_string(),
            mascot: "sunbird".to_string(),
            color: "#e07b18".to_string(),
            examples: vec![
                "今日重点：关注的 3 个上游仓库发布了安全补丁；附亮色概览看板与变更摘要。".to_string(),
                "其余 6 个信源今日无实质更新，已自动折叠免打扰。".to_string(),
            ],
            skills: vec![BotTemplateSkill {
                id: "brief-dashboard".to_string(),
                name: "brief-dashboard".to_string(),
                line: "高信噪比资讯提炼与亮色 HTML 简报看板排版规范".to_string(),
                markdown: SKILL_BRIEF_DASHBOARD,
            }],
            schedules: vec![BotTemplateSchedule {
                id: "weekday-morning-brief".to_string(),
                name: "每日简报推送".to_string(),
                when_label: "工作日 09:00".to_string(),
                what_label: "汇总关注主题动态并生成亮色简报看板".to_string(),
                schedule: ScheduleRule::Weekly {
                    weekdays: vec![1, 2, 3, 4, 5],
                    hour: 9,
                    minute: 0,
                },
                prompt: "请按照 SOUL.md 与 MEMORY.md 中记录的关注主题，搜集上次简报以来的重要新进展，使用 brief-dashboard 技能输出今日亮色简报看板；若无重要变化则简短说明即可。".to_string(),
                precheck: None,
            }],
        },
        BotTemplate {
            id: "commitment-tracker".to_string(),
            category: BotTemplateCategory::Daily,
            name: "待办与承诺跟进".to_string(),
            line: "帮你盯住跨天待办、承诺过的回复与截止日期，绝不让重要事项悄悄沉底。".to_string(),
            purpose: "记录并持续跟进主人的跨天待办、外部承诺与关键截止节点，到期或停滞时主动提醒并协助推进闭环。".to_string(),
            watches: "事项看板中的开放待办、等待外部回复的事项与临近截止日".to_string(),
            does: "随手将口头交代转化为结构化事项卡，按日盘点逾期或卡壳项并给出下一步建议。".to_string(),
            reports: "在本主对话与右侧事项看板同步提醒（预置每日 16:30 盘点任务，默认关闭）".to_string(),
            first_chat: "问你手头当前最怕忘掉的一两件事，当场建好第一张事项卡并确认提醒习惯。".to_string(),
            mascot: "otter".to_string(),
            color: "#1d8f65".to_string(),
            examples: vec![
                "今天下午有 2 项待办临近截止：#2 合同核对（待你拍板）、#5 客户回访。".to_string(),
                "#4 已等待外部反馈满 3 天，需要我先起草一版催促消息吗？".to_string(),
            ],
            skills: vec![BotTemplateSkill {
                id: "task-organizer".to_string(),
                name: "task-organizer".to_string(),
                line: "跨天事项建卡、状态流转与防遗忘跟进规范".to_string(),
                markdown: SKILL_TASK_ORGANIZER,
            }],
            schedules: vec![BotTemplateSchedule {
                id: "daily-commitment-check".to_string(),
                name: "每日待办与截止盘点".to_string(),
                when_label: "每天 16:30".to_string(),
                what_label: "盘点临近截止与等待超时的开放事项".to_string(),
                schedule: ScheduleRule::Daily {
                    hour: 16,
                    minute: 30,
                },
                prompt: "检查当前所有未完结的事项（`bot_items` 的 `action=\"list\"`）：挑出今天到期、等待超时或需要主人拍板的事项，按紧急度用几行精炼提醒主人；若全部正常推进且无紧急项，一句简报即可。".to_string(),
                precheck: None,
            }],
        },
        BotTemplate {
            id: "code-review".to_string(),
            category: BotTemplateCategory::Coding,
            name: "代码审查管家".to_string(),
            line: "审查指定项目的 PR 或本地未提交改动，按文件行号指出真实缺陷与漏测路径。".to_string(),
            purpose: "负责审查主人指定的本地登记项目代码改动与 Pull Request，找出潜在 Bug、并发与边界漏洞及缺失测试。".to_string(),
            watches: "主人指定登记项目中的待审 PR、分支差异与未提交变更".to_string(),
            does: "只读分析代码变更，按严重度列出带精确文件行号的风险点与测试缺口，未经允许不擅自改代码或发评论。".to_string(),
            reports: "在本主对话输出结构化审查报告".to_string(),
            first_chat: "询问你想先覆盖哪个已登记项目仓库，随后可立即对当前最新分支改动或指定 PR 做一次示范审查。".to_string(),
            mascot: "owl".to_string(),
            color: "#6d48e5".to_string(),
            examples: vec![
                "src/store.rs:142 重试计数在成功后未清零，二次网络抖动会提前中断重试。".to_string(),
                "新增的超时取消分支缺少回归单测覆盖。".to_string(),
            ],
            skills: vec![BotTemplateSkill {
                id: "pr-review-checklist".to_string(),
                name: "pr-review-checklist".to_string(),
                line: "高信噪比代码与 PR 缺陷审查清单".to_string(),
                markdown: SKILL_PR_REVIEW_CHECKLIST,
            }],
            schedules: vec![],
        },
        BotTemplate {
            id: "bug-investigator".to_string(),
            category: BotTemplateCategory::Coding,
            name: "Bug 复现与定位".to_string(),
            line: "接手报错日志或故障现象，开独立工作树复现并揪出根因，等你点头再动手修复。".to_string(),
            purpose: "专门调查疑难报错与线上/本地缺陷：在隔离 worktree 中编写最小复现、定位根因代码行，并给出稳妥修复方案供主人拍板。".to_string(),
            watches: "主人丢过来的报错堆栈、故障现象描述与目标代码仓库".to_string(),
            does: "拉起独立 worktree 子代理复现问题并定位根因，将修复方案挂到事项卡等待主人确认后再实施修改。".to_string(),
            reports: "在本主对话汇报复现步骤、根因位置与候选修复方案".to_string(),
            first_chat: "询问主要负责哪个项目仓库，或者让你直接把手头正在头疼的一条报错/现象发过来立刻开查。".to_string(),
            mascot: "fox".to_string(),
            color: "#d94e34".to_string(),
            examples: vec![
                "已在独立 worktree 稳定复现：尾行无换行符时粘贴流提前截断。".to_string(),
                "根因位于 parser.rs:88 结束标记先于末块刷新。确认后我直接补单测并修复？".to_string(),
            ],
            skills: vec![BotTemplateSkill {
                id: "bug-reproduction".to_string(),
                name: "bug-reproduction".to_string(),
                line: "隔离 worktree 复现、根因定位与确认后修复规范".to_string(),
                markdown: SKILL_BUG_REPRODUCTION,
            }],
            schedules: vec![],
        },
        BotTemplate {
            id: "unreviewed-work".to_string(),
            category: BotTemplateCategory::Coding,
            name: "未审阅改动日报".to_string(),
            line: "每天汇总本机各项目与子对话里跑完但还没审阅、没提交或没合入的改动。".to_string(),
            purpose: "定期巡检本机登记项目与独立工作树，列出已完成但尚未审阅、未提交或长期搁置的代码改动规模与时间。".to_string(),
            watches: "Kivio 已登记项目及其工作树分支、未提交改动".to_string(),
            does: "只读汇总各工作区的改动行数、最后活跃时间与分支状态，绝不自行删除或重置任何工作区。".to_string(),
            reports: "在本主对话输出清晰盘点清单（预置工作日 09:30 定时盘点，默认关闭）".to_string(),
            first_chat: "询问要纳入盘点的项目范围，当场为你快速扫一遍目前未提交/未审阅的工作区现状。".to_string(),
            mascot: "beaver".to_string(),
            color: "#475e7b".to_string(),
            examples: vec![
                "feature/auth-refactor 工作树昨日已完成（+280 / -45 行），尚未提交或建 PR。".to_string(),
                "另有 2 个实验分支已静置超过 10 天，包含少量未暂存修改。".to_string(),
            ],
            skills: vec![],
            schedules: vec![BotTemplateSchedule {
                id: "weekday-unreviewed-scan".to_string(),
                name: "工作日未审阅改动盘点".to_string(),
                when_label: "工作日 09:30".to_string(),
                what_label: "盘点各登记项目与工作树中待审阅或未提交的代码变更".to_string(),
                schedule: ScheduleRule::Weekly {
                    weekdays: vec![1, 2, 3, 4, 5],
                    hour: 9,
                    minute: 30,
                },
                prompt: "只读检查 SOUL.md 中约定的已登记项目及关联子对话工作区，列出有未提交改动或已完成但未审阅的分支（包含变更规模与更新时间），按最近完成优先排列。".to_string(),
                precheck: None,
            }],
        },
        BotTemplate {
            id: "weekly-notes".to_string(),
            category: BotTemplateCategory::Content,
            name: "周报与纪要整理".to_string(),
            line: "把零散工作记录、已完成事项与项目提交一键提炼成结构化周报或会议纪要。".to_string(),
            purpose: "收集主人的阶段性工作成果、已完成事项流水与仓库提交记录，按偏好的文风整理成可直接交付的周报、复盘或会议纪要。".to_string(),
            watches: "事项流水账、主人投喂的零散记录/会议文本与关联项目提交历史".to_string(),
            does: "提炼核心成果、关键数据与下周计划，去除口水话，保持固定干净的排版模板。".to_string(),
            reports: "在本主对话交付成稿（预置每周五 17:00 自动起草周报，默认关闭）".to_string(),
            first_chat: "询问你平时写周报或纪要习惯包含哪几个板块（或让你贴一份过往样例），立刻把格式记进 SOUL.md。".to_string(),
            mascot: "penguin".to_string(),
            color: "#c43c72".to_string(),
            examples: vec![
                "本周完成：上线 Bot 存储引擎与看板闭环（关联 #1、#2），修复 3 项并发边界问题。".to_string(),
                "下周计划：接入飞书单连接器通道并完成端到端回归测试。".to_string(),
            ],
            skills: vec![BotTemplateSkill {
                id: "status-brief".to_string(),
                name: "status-brief".to_string(),
                line: "高密度周报、站会总结与会议纪要成稿规范".to_string(),
                markdown: SKILL_STATUS_BRIEF,
            }],
            schedules: vec![BotTemplateSchedule {
                id: "friday-weekly-draft".to_string(),
                name: "周五周报初稿生成".to_string(),
                when_label: "每周五 17:00".to_string(),
                what_label: "汇总本周完成事项与进展，自动起草周报初稿".to_string(),
                schedule: ScheduleRule::Weekly {
                    weekdays: vec![5],
                    hour: 17,
                    minute: 0,
                },
                prompt: "读取本月的 memory/journal 流水账、本周更新的事项以及 SOUL.md 中约定的项目进展，使用 status-brief 技能起草本周周报初稿供主人审阅。".to_string(),
                precheck: None,
            }],
        },
        BotTemplate {
            id: "data-analyst".to_string(),
            category: BotTemplateCategory::Content,
            name: "数据统计与图表分析".to_string(),
            line: "用 Python（pandas / matplotlib）对 CSV/Excel/日志做严谨统计计算并出浅色图表。".to_string(),
            purpose: "专门负责数据处理、指标计算、趋势对比与图表绘制：一律通过 Python 脚本精确运算并输出高清浅色图表与业务解读。".to_string(),
            watches: "主人提供的 CSV/Excel 表格、JSON 日志或本地数据目录".to_string(),
            does: "用 pandas 清洗聚合数据、核验异常值，用 matplotlib 生成浅色主题统计图并提炼关键结论。".to_string(),
            reports: "在本主对话直接呈现统计结论、导出图表与可复现脚本（预置 inbox/ 文件变更直唤任务，默认关闭）".to_string(),
            first_chat: "询问你手头常看哪类表格或数据指标（也可以直接拖一份文件进来），当场跑通首份统计分析。".to_string(),
            mascot: "dolphin".to_string(),
            color: "#14849b".to_string(),
            examples: vec![
                "已用 pandas 核算 1.2 万行订单：华东区复购率环比 +8.4%，异常退单集中在 SKU-19。".to_string(),
                "浅色趋势对比图与清洗后汇总表已保存在家目录 reports/ 下。".to_string(),
            ],
            skills: vec![BotTemplateSkill {
                id: "data-charting".to_string(),
                name: "data-charting".to_string(),
                line: "Python 精确统计核算与浅色高可读图表绘制规范".to_string(),
                markdown: SKILL_DATA_CHARTING,
            }],
            schedules: vec![BotTemplateSchedule {
                id: "inbox-data-watch".to_string(),
                name: "收件箱新数据自动分析".to_string(),
                when_label: "文件变更 · inbox/".to_string(),
                what_label: "往家目录 inbox/ 放入 CSV / Excel / JSON 数据文件时即时唤醒统计作图（零轮询消耗）".to_string(),
                schedule: ScheduleRule::FileWatch {
                    path: "inbox".to_string(),
                    patterns: vec![
                        "*.csv".to_string(),
                        "*.tsv".to_string(),
                        "*.xlsx".to_string(),
                        "*.xls".to_string(),
                        "*.json".to_string(),
                    ],
                    debounce_seconds: 3,
                    recursive: true,
                },
                prompt: "家目录 inbox/ 中收到新的数据文件：{{files}}。请使用 data-charting 技能编写 Python 脚本核验字段与异常值、完成关键统计汇总并绘制浅色明亮背景图表向主人汇报。".to_string(),
                precheck: None,
            }],
        },
    ]
}

pub fn find_template(id: &str) -> Option<BotTemplate> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return None;
    }
    builtin_templates()
        .into_iter()
        .find(|template| template.id == trimmed)
}
