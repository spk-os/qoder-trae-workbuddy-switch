//! Trae 思考档位（`reasoning_effort`）的映射与注入 —— issue #127。
//!
//! ## 问题
//!
//! OpenAI 兼容客户端把档位放在**顶层** `reasoning_effort`（`low` / `medium` / `high`…），
//! 而 Trae 的档位词表是**模型自己声明的**、而且是另一套名字（实测出现过
//! `light` / `high` / `extra_high`）。网关此前对 `reasoning_effort` **完全不碰**：
//! 不校验、不转换、原样透传 ⇒ 上游按未知字段忽略，等于「配了不生效」。
//!
//! ## 为什么默认**不注入**（与本仓 `forward_images_enabled` 同一条纪律）
//!
//! 上游收不收 `model_info.reasoning_effort_level`、收错了是静默忽略还是 `4001`，
//! **没有实测证据**。可参考的线索只有两条：
//!
//! 1. Trae 原生客户端把档位放在 `model_info.reasoning_effort_level`（issue #127 的
//!    `renderer.log` 实测，取值 `extra_high`）；
//! 2. 第三方实现把档位放在 `custom_model.reasoning_effort`。
//!
//! 两条都不是「我们这条链路」的实测。贸然默认开启，一旦上游严格校验就是**把
//! 「配了不生效」换成「整条请求 4001」** —— 那更糟。所以：
//!
//! ```text
//! BUDDY_SWITCH_TRAE_REASONING_EFFORT=1   # 1 / on / true / yes
//! ```
//!
//! 打开后**只做加法**：在请求体里补 `model_info.reasoning_effort_level`，
//! 顶层 `reasoning_effort` 原样留着（上游忽略它，删了反而少一条对照线索）。
//!
//! ## 词表从哪来
//!
//! 用**客户端清单里该模型自己声明的 `efforts`**（`state.vscdb` 的
//! `reasoning_effort_config.options`，见 core 的 `trae::model_list`）：那是上游亲口说的
//! 「这个模型支持哪些档」。声明为空（`—` 那些模型）⇒ **不映射也不注入** ——
//! 没声明就没有正确答案，编一个值上去只是换一种猜。
//!
//! ## 强度序
//!
//! [`trae_rank`] 把两套名字并到同一条强度轴上（`light`≈`low`、`extra_high`≈`xhigh`）。
//! 这些别名来自**实际观测到的取值**，不是一份规格文档 —— 新增取值时加一行即可，
//! 认不出的取值一律返回 `None`（不处理），绝不当成 0 或最高档。
//!
//! ## 默认档注入（客户端没带档位时按模型兜底）
//!
//! 有的上游模型在客户端清单里声明 `default_level=extra_high`（最高档）。客户端**完全不提**
//! 思考档时，上游就按这个最高默认档跑：思考把 16000 输出硬顶吃满，正文被挤成零。
//! 这不是客户端「显式要求最高档」，只是没表态，所以网关可以替它挑一个更安全的档位
//! （如 `high`，比默认 `extra_high` 降一档）。
//!
//! 配置格式（逗号分隔、`model=level`，模型名大小写不敏感；脏段一律忽略）：
//!
//! ```text
//! BUDDY_SWITCH_TRAE_EFFORT_DEFAULT=minimax-m4=high,other-model=medium
//! ```
//!
//! 作用域边界：策略键**只按模型名匹配**，不区分 variant / function —— 同名模型在所有
//! 程序位 / 区域会一起吃同一条策略。
//!
//! 规则：
//! - 受 [`injection_enabled`]（`BUDDY_SWITCH_TRAE_REASONING_EFFORT`）总开关门禁 ——
//!   默认档注入也是「往上游送 `reasoning_effort_level`」，同一条未知风险；
//! - **客户端显式值永远优先**：顶层 `reasoning_effort` 走既有映射路径不受影响；
//!   客户端自己塞了 `model_info.reasoning_effort_level` 时策略**不覆盖**（只做加法，
//!   值为 `null` 除外 —— 那是 SDK 常见的「字段占位序列化」，视为没塞）；
//! - **「没表态」统一口径**：顶层 `reasoning_effort` 缺失 / `null` / 非字符串 /
//!   空白字符串都算没表态，走策略分支（此前空白字符串会被映射内核判空后静默不注入，
//!   现在配了策略就注入 —— 这是刻意统一）；
//! - 策略档走 [`map_effort`] 的**纯强度序**，而不是 [`map_effort_for_entry`]：
//!   后者会把 `medium` 映射回「条目声明的默认档」，对 `default_level=extra_high` 的模型
//!   就是原样回到 `extra_high` —— 恰好是这条机制要避开的坑。策略档表达的是「请求强度」，
//!   按强度序落到该模型实际支持的低档才是本意。
//!
//! ## 开启后的成本
//!
//! 开关打开后，只有**带显式档位**或**配了策略**的请求才会读一次客户端清单
//! （`state.vscdb`），与 `/v1/models` 的成本同级；两者都没有的请求在入口处短路、
//! 零额外 IO。开关默认关时同样零额外 IO。

use serde_json::{Map, Value};

use buddy_switch_core::modules::trae::model_list::read_client_model_list;
use buddy_switch_core::modules::trae::variant::TraeVariant;

/// 打开注入的环境变量（默认关，理由见模块头）。
pub const ENV_INJECT: &str = "BUDDY_SWITCH_TRAE_REASONING_EFFORT";

/// 按模型配置的默认思考档：`model=level[,model=level…]`（见模块头「默认档注入」）。
///
/// 只在 [`injection_enabled`] 打开时才生效，且客户端没带任何档位时才由网关兜底。
pub const ENV_DEFAULT_EFFORT: &str = "BUDDY_SWITCH_TRAE_EFFORT_DEFAULT";

/// 解析 `model=level[,model=level…]` 文本，返回给定模型的策略档（纯内核，可单测）。
///
/// 规则（见模块头）：逐段 `trim`；`=` 缺失、模型名空、档位值空 ⇒ **忽略该段**
/// （不猜、不报错）；模型名大小写不敏感；重复模型名取**第一个**。原样返回档位文本，
/// 不做词表校验 —— 认不出的档位由 [`map_effort`] 在映射阶段返回 `None`。
pub fn parse_default_effort(raw: &str, model: &str) -> Option<String> {
    let model_trimmed = model.trim();
    if model_trimmed.is_empty() {
        return None;
    }
    for segment in raw.split(',') {
        let Some((name, level)) = segment.split_once('=') else {
            continue;
        };
        let name = name.trim();
        let level = level.trim();
        if name.is_empty() || level.is_empty() {
            continue;
        }
        if name.eq_ignore_ascii_case(model_trimmed) {
            return Some(level.to_string());
        }
    }
    None
}

/// 读 [`ENV_DEFAULT_EFFORT`] 并取出该模型的策略档；未配置或未命中 ⇒ `None`。
pub fn default_effort_for(model: &str) -> Option<String> {
    let raw = std::env::var(ENV_DEFAULT_EFFORT).ok()?;
    parse_default_effort(&raw, model)
}

/// 是否把档位上送给上游。
///
/// 布尔解析与 `BUDDY_SWITCH_ANTHROPIC_FORWARD_IMAGES` / `BUDDY_SWITCH_QODER_KEEP_TOPLEVEL_IMAGES`
/// 同形（`1` / `on` / `true` / `yes`）。
pub fn injection_enabled() -> bool {
    std::env::var(ENV_INJECT)
        .ok()
        .map(|raw| {
            matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "1" | "on" | "true" | "yes"
            )
        })
        .unwrap_or(false)
}

/// 档位名 → 强度序（0 最弱）。认不出 ⇒ `None`（**不猜**）。
///
/// 与 `crate::outbound::effort::effort_rank` 是**两条独立的轴**：那条给 WorkBuddy 的
/// DeepSeek 静态表用（`off < minimal < low < medium < high < xhigh < max`），
/// 这条多了 Trae 侧观测到的 `light` / `extra_high` 两个别名。刻意不合并 ——
/// 两边的词表来源不同（一个是规格，一个是观测），合并会让任何一边的新取值污染另一边。
pub fn trae_rank(name: &str) -> Option<u8> {
    match name.trim().to_ascii_lowercase().as_str() {
        "off" => Some(0),
        "minimal" => Some(1),
        // ★ `light` 是 Trae 清单里的实际取值，功能上等价于「低档」。
        "light" | "low" => Some(2),
        "medium" => Some(3),
        "high" => Some(4),
        // ★ `extra_high` 同上（issue #127 的 renderer.log 实测值）。
        "extra_high" | "xhigh" => Some(5),
        "max" => Some(6),
        _ => None,
    }
}

/// 把请求档位映射到该模型**自己声明**的档位。
///
/// 规则（与 `outbound::effort::adjust_effort` 同一条降级思路）：
/// 1. 已在声明列表里（大小写不敏感）⇒ 返回**声明里的写法**（大小写以声明为准）；
/// 2. 否则取「不高于请求档的声明档中最高的那个」；
/// 3. 所有声明档都更高 ⇒ 取最低那个（floored）；
/// 4. 声明为空 / 请求档认不出 ⇒ `None`（不改写、不注入）。
pub fn map_effort(requested: &str, declared: &[String]) -> Option<String> {
    let requested_trimmed = requested.trim();
    if requested_trimmed.is_empty() || declared.is_empty() {
        return None;
    }
    if let Some(exact) = declared
        .iter()
        .find(|effort| effort.eq_ignore_ascii_case(requested_trimmed))
    {
        return Some(exact.clone());
    }
    let requested_rank = trae_rank(requested_trimmed)?;

    let mut at_or_below: Option<(u8, &String)> = None;
    for effort in declared {
        let Some(rank) = trae_rank(effort) else {
            continue;
        };
        if rank <= requested_rank && at_or_below.map(|(cur, _)| rank > cur).unwrap_or(true) {
            at_or_below = Some((rank, effort));
        }
    }
    if let Some((_, effort)) = at_or_below {
        return Some(effort.clone());
    }
    // 全部高于请求档 ⇒ 退最低（与参考实现 `floored` 同义）。
    declared
        .iter()
        .filter_map(|effort| trae_rank(effort).map(|rank| (rank, effort)))
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, effort)| effort.clone())
}

/// 条目级映射：在 [`map_effort`] 的强度序回退之前，优先采用该模型**自己声明的默认档**。
///
/// 背景（issue #154 C02）：OpenAI 客户端常发 `medium`，而本机实测 Trae 词表只有
/// `light / high / extra_high`（没有 `medium`），且大量 `["light","high"]` 模型的
/// `default_level` 是 `high`。纯强度序「取不高于请求档的最高档」会把 `medium` 一律降到
/// `light`，与该条目自身的默认档相悖（审计原话「medium 按条目声明，不要一律降 light」）。
///
/// 规则：
/// 1. 精确命中声明（大小写不敏感）⇒ 返回声明写法；
/// 2. 请求档为 `medium`、且条目声明了落在 options 内的 `default_effort` ⇒ 用该默认档
///    （**按条目声明**，不同模型可得到不同结果）；
/// 3. 其余情况（含 medium 但条目无可用默认档）走 [`map_effort`] 强度序回退，
///    `low/high/xhigh/max` 的既有行为不变。
pub fn map_effort_for_entry(
    requested: &str,
    declared: &[String],
    default_effort: Option<&str>,
) -> Option<String> {
    let requested_trimmed = requested.trim();
    if requested_trimmed.is_empty() || declared.is_empty() {
        return None;
    }
    if let Some(exact) = declared
        .iter()
        .find(|effort| effort.eq_ignore_ascii_case(requested_trimmed))
    {
        return Some(exact.clone());
    }
    if requested_trimmed.eq_ignore_ascii_case("medium") {
        if let Some(default_effort) = default_effort
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            if let Some(declared_default) = declared
                .iter()
                .find(|effort| effort.eq_ignore_ascii_case(default_effort))
            {
                return Some(declared_default.clone());
            }
        }
    }
    map_effort(requested_trimmed, declared)
}

/// 该模型在客户端清单里声明的档位与默认档（优先取当前 function 分组的条目）。
///
/// 为什么取「第一个非空」而不是合并全部分组：同一模型会在多个 function 分组里出现，
/// 而档位是**按 (function, 模型) 下发**的 —— 合并会把别的程序位的档位混进来，
/// 变成「看得见、用不了」（与 `payload::servable_entries` 的处理同源）。
///
/// 第一遍优先匹配 [`TraeVariant::function`] 对应的程序位分组（与 `/v1/models` 出口同源，
/// 做到「按条目」取本程序位的声明）；该分组没有非空声明时，第二遍跨分组兜底，
/// 保留改造前「第一个非空分组」的行为。
pub fn declared_effort_entry(
    variant: TraeVariant,
    model: &str,
) -> Option<(Vec<String>, Option<String>)> {
    let list = read_client_model_list(variant);
    let primary_function = variant.function();
    for group in &list.groups {
        if group.function != primary_function {
            continue;
        }
        for entry in &group.models {
            if entry.name == model && !entry.efforts.is_empty() {
                return Some((entry.efforts.clone(), entry.default_effort.clone()));
            }
        }
    }
    for group in &list.groups {
        for entry in &group.models {
            if entry.name == model && !entry.efforts.is_empty() {
                return Some((entry.efforts.clone(), entry.default_effort.clone()));
            }
        }
    }
    None
}

/// 该模型在客户端清单里声明的档位（[`declared_effort_entry`] 的档位部分）。
pub fn declared_efforts(variant: TraeVariant, model: &str) -> Vec<String> {
    declared_effort_entry(variant, model)
        .map(|(efforts, _)| efforts)
        .unwrap_or_default()
}

/// 客户端在顶层**显式表态**的档位名（已 `trim`）。
///
/// 「没表态」的统一口径（模块头）：缺失 / `null` / 非字符串 / 空白字符串一律视为没表态
/// ⇒ 走默认档策略分支。此前空白字符串会被映射内核判空后静默不注入；统一后配了策略
/// 就会注入策略档 —— 这是刻意对齐（`null` 与 `""` 都是客户端「有这个字段但没填」）。
fn explicit_toplevel_effort(object: &Map<String, Value>) -> Option<&str> {
    object
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// 按开关把档位注入请求体（**只加不减**）。
///
/// 返回实际注入的档位（未注入时为 `None`），供调用方打一行诊断日志。
///
/// 注入位置是 `model_info.reasoning_effort_level`（原生客户端的字段位置）。
/// **已有 `model_info` 对象时合并进去**，不整块替换 —— 未来若上游要求更多
/// `model_info` 子字段，这里不能把它们冲掉。
pub fn inject_effort_level(
    object: &mut Map<String, Value>,
    variant: TraeVariant,
    model: &str,
) -> Option<String> {
    if !injection_enabled() {
        return None;
    }
    // 先取策略档（只读 env）：客户端没显式档位、也没配策略 ⇒ 不可能注入，
    // 直接短路**不读 `state.vscdb`**（零 IO）。顺序刻意放在清单读取之前。
    let policy_effort = default_effort_for(model);
    if explicit_toplevel_effort(object).is_none() && policy_effort.is_none() {
        return None;
    }
    // 按条目取本程序位声明的档位与默认档（issue #154 C02：medium 按条目默认档映射）。
    let (declared, default_effort) = declared_effort_entry(variant, model)?;
    inject_effort_level_with_policy(
        object,
        &declared,
        default_effort.as_deref(),
        policy_effort.as_deref(),
        true,
    )
}

/// [`inject_effort_level`] 的纯函数内核（`enabled` 显式传入 ⇒ 可单测）。
///
/// 不带条目默认档，`medium` 走纯强度序回退（保留改造前行为，供既有单测钉死）。
pub fn inject_effort_level_with(
    object: &mut Map<String, Value>,
    declared: &[String],
    enabled: bool,
) -> Option<String> {
    inject_effort_level_with_entry(object, declared, None, enabled)
}

/// 带条目默认档的注入内核：`default_effort` 参与 [`map_effort_for_entry`] 的 medium 映射。
pub fn inject_effort_level_with_entry(
    object: &mut Map<String, Value>,
    declared: &[String],
    default_effort: Option<&str>,
    enabled: bool,
) -> Option<String> {
    inject_effort_level_with_policy(object, declared, default_effort, None, enabled)
}

/// 带「策略默认档」的注入内核。
///
/// 参数与既有内核的区别：
/// - `entry_default`：条目**声明的**默认档，参与 [`map_effort_for_entry`] 的 medium 映射
///   （issue #154 C02 语义原样保留）；
/// - `policy_effort`：网关按模型配置的**兜底策略档**（[`ENV_DEFAULT_EFFORT`]），只在客户端
///   完全没带档位时使用。
///
/// 决策顺序：
/// 1. `!enabled` ⇒ `None`；
/// 2. 顶层 `reasoning_effort` **显式表态**（字符串且 `trim` 后非空）⇒ 走既有
///    [`map_effort_for_entry`] 路径（客户端显式优先）；缺失 / `null` / 非字符串 /
///    空白字符串都算没表态（与模块头同一口径），往下走策略分支；
/// 3. 没表态、`policy_effort` 有值、但客户端已在 `model_info.reasoning_effort_level`
///    塞了**非 null** 的值 ⇒ `None`（客户端显式值不被策略覆盖，只做加法；`null` 视为
///    没塞，见下）；
/// 4. 没表态、`policy_effort` 有值、`model_info` 里没这个键 → 用 [`map_effort`] 的
///    **纯强度序**把策略映射到声明档后注入。★刻意不用 `map_effort_for_entry`：
///    后者会把 `medium` 映射回条目默认档，对 `default_level=extra_high` 的模型就是
///    `extra_high` —— 正是默认档注入要避开的满档思考坑；
/// 5. `policy_effort` 为 `None` ⇒ `None`（现状不变）。
pub fn inject_effort_level_with_policy(
    object: &mut Map<String, Value>,
    declared: &[String],
    entry_default: Option<&str>,
    policy_effort: Option<&str>,
    enabled: bool,
) -> Option<String> {
    if !enabled {
        return None;
    }
    let chosen = if let Some(requested) = explicit_toplevel_effort(object) {
        // 客户端显式带了顶层档位 ⇒ 既有路径，逐字不变。
        map_effort_for_entry(requested, declared, entry_default)?
    } else {
        let policy_effort = policy_effort?;
        // 客户端已显式塞了档位 ⇒ 策略只加不减，不覆盖。
        // `null` 例外：它是 SDK 常见的「字段占位序列化」（`"reasoning_effort_level": null`），
        // 等于没填，策略可注入；非 null（任何类型）一律视为已塞 —— 脏值不覆盖，
        // 宁可不动也不能把客户端传的东西改成猜的档位。
        let already_set = object
            .get("model_info")
            .and_then(Value::as_object)
            .and_then(|info| info.get("reasoning_effort_level"))
            .is_some_and(|value| !value.is_null());
        if already_set {
            return None;
        }
        map_effort(policy_effort, declared)?
    };

    let slot = object
        .entry("model_info")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(info) = slot.as_object_mut() else {
        // `model_info` 被客户端塞成了非对象（脏数据）：**不覆盖**，也不猜该放哪。
        return None;
    };
    info.insert(
        "reasoning_effort_level".to_string(),
        Value::String(chosen.clone()),
    );
    Some(chosen)
}

/// 给 `/v1/models` 的单个条目补思考档位声明（issue #127 的第 1 个诉求）。
///
/// 只写**清单里真的有**的信息：
/// - `thinking`：`supported` / `unsupported` / `unknown`（与 [`crate::trae::payload`] 的
///   `ThinkingSupport` 同义，**未下发 ≠ 不支持**）；
/// - `reasoning_effort`：`{ "options": [...], "default": "high" }`，声明为空时**整个键省略**
///   （不写 `[]`，那会被客户端读成「支持 0 个档位」）。
///
/// `advertise_efforts` 与注入开关同源（issue #154 C02）：**关闭时不写 `reasoning_effort`
/// 档位对象**，避免「`/v1/models` 看得见档位、请求却不注入」的半开状态。`thinking` 是
/// 能力声明而非档位，仍照常写出（纯加法，OpenAI 客户端忽略未知键）。
pub fn annotate_model_entry(
    entry: &mut Value,
    model: &str,
    list: &buddy_switch_core::modules::trae::model_list::ClientModelList,
    advertise_efforts: bool,
) {
    let mut found: Option<(&Vec<String>, Option<&String>, &str)> = None;
    for group in &list.groups {
        for item in &group.models {
            if item.name == model {
                found = Some((
                    &item.efforts,
                    item.default_effort.as_ref(),
                    match item.thinking {
                        buddy_switch_core::modules::trae::model_list::ThinkingSupport::Supported => {
                            "supported"
                        }
                        buddy_switch_core::modules::trae::model_list::ThinkingSupport::Unsupported => {
                            "unsupported"
                        }
                        buddy_switch_core::modules::trae::model_list::ThinkingSupport::Unknown => {
                            "unknown"
                        }
                    },
                ));
                break;
            }
        }
        if found.is_some() {
            break;
        }
    }
    let Some((efforts, default_effort, thinking)) = found else {
        return;
    };
    let Some(object) = entry.as_object_mut() else {
        return;
    };
    object.insert("thinking".to_string(), Value::String(thinking.to_string()));
    // 开关关闭时不宣传档位（C02）：`reasoning_effort` 整个键省略，`thinking` 保留。
    if advertise_efforts && !efforts.is_empty() {
        let mut spec = Map::new();
        spec.insert(
            "options".to_string(),
            Value::Array(efforts.iter().cloned().map(Value::String).collect()),
        );
        if let Some(default_effort) = default_effort {
            spec.insert("default".to_string(), Value::String(default_effort.clone()));
        }
        object.insert("reasoning_effort".to_string(), Value::Object(spec));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declared(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn exact_match_wins_and_keeps_declared_spelling() {
        // 客户端发 `HIGH`，清单声明 `high` ⇒ 用清单的写法（上游认清单）。
        assert_eq!(
            map_effort("HIGH", &declared(&["light", "high"])),
            Some("high".into())
        );
        assert_eq!(
            map_effort("light", &declared(&["light", "high"])),
            Some("light".into())
        );
    }

    /// ★ 核心：OpenAI 的 `low`/`medium` 落在 `light`，`high` 及以上落在 `high`。
    #[test]
    fn openai_scale_falls_back_to_nearest_declared_level() {
        let options = declared(&["light", "high"]);
        assert_eq!(map_effort("minimal", &options), Some("light".into()));
        assert_eq!(map_effort("low", &options), Some("light".into()));
        assert_eq!(map_effort("medium", &options), Some("light".into()));
        assert_eq!(map_effort("high", &options), Some("high".into()));
        assert_eq!(map_effort("max", &options), Some("high".into()));

        // 三档词表里 `extra_high` 是最高档；`xhigh` 认它。
        let three = declared(&["light", "high", "extra_high"]);
        assert_eq!(map_effort("xhigh", &three), Some("extra_high".into()));
        assert_eq!(map_effort("max", &three), Some("extra_high".into()));
    }

    /// 所有声明档都高于请求档 ⇒ 退最低（floored），不是「不处理」。
    #[test]
    fn request_below_every_declared_level_falls_to_the_lowest() {
        let options = declared(&["high", "extra_high"]);
        assert_eq!(map_effort("off", &options), Some("high".into()));
        assert_eq!(map_effort("minimal", &options), Some("high".into()));
    }

    #[test]
    fn unknown_request_or_empty_declaration_is_left_alone() {
        assert_eq!(map_effort("banana", &declared(&["light", "high"])), None);
        assert_eq!(map_effort("high", &[]), None);
        assert_eq!(map_effort("", &declared(&["high"])), None);
        // 声明里全是认不出的取值 ⇒ 不猜（否则会往上游送一个没人见过的档位）。
        assert_eq!(map_effort("high", &declared(&["weird", "odd"])), None);
    }

    #[test]
    fn trae_rank_merges_aliases_and_rejects_unknown() {
        assert_eq!(trae_rank("light"), trae_rank("low"));
        assert_eq!(trae_rank("extra_high"), trae_rank("xhigh"));
        assert!(trae_rank("light").unwrap() < trae_rank("high").unwrap());
        assert!(trae_rank("high").unwrap() < trae_rank("extra_high").unwrap());
        assert_eq!(trae_rank("turbo"), None);
    }

    fn client_model(
        name: &str,
        efforts: &[&str],
        default: Option<&str>,
    ) -> buddy_switch_core::modules::trae::model_list::ClientModel {
        use buddy_switch_core::modules::trae::model_list::{ClientModel, ThinkingSupport};
        ClientModel {
            name: name.to_string(),
            display_name: name.to_string(),
            model_type: String::new(),
            multimodal: false,
            is_default: false,
            is_preset: true,
            is_new: false,
            is_beta: false,
            is_bypass: false,
            context_window: None,
            context_window_max: None,
            prompt_max_tokens: None,
            max_tokens: None,
            credits_rate: None,
            discount_rate: None,
            discount_before_rate: None,
            discount_percent: None,
            discount_time_windows: Vec::new(),
            discount_time_zone: None,
            free_campaign: false,
            free_activity_id: None,

            efforts: efforts.iter().map(|value| value.to_string()).collect(),
            default_effort: default.map(str::to_string),
            thinking: if efforts.is_empty() {
                ThinkingSupport::Unknown
            } else {
                ThinkingSupport::Supported
            },
            // issue #154 C04：证据字段，测试构造默认「上游未下发」。
            config_source: None,
            // issue #154 B01/B02：core ClientModel 新增字段，测试夹具统一给默认值。
            context_window_tokens: None,
            status: None,
            usage: None,
            is_custom_model: false,
            provider: None,
            display_contact_config: None,
            is_invisible: false,
            config_switch_off: false,
        }
    }

    fn list_of(
        models: Vec<buddy_switch_core::modules::trae::model_list::ClientModel>,
    ) -> buddy_switch_core::modules::trae::model_list::ClientModelList {
        use buddy_switch_core::modules::trae::model_list::{ClientModelGroup, ClientModelList};
        ClientModelList {
            variant: "trae_cn".into(),
            variant_label: "Trae".into(),
            source: "client-cache".into(),
            read_at: 0,
            data_dir: None,
            uid: None,
            groups: vec![ClientModelGroup {
                function: "chat_v3".into(),
                models,
            }],
            servable_names: Vec::new(),
            note: None,
        }
    }

    /// ★ issue #127 的第 1 个诉求：`/v1/models` 要能看出「这个模型支持哪些档位」。
    #[test]
    fn annotate_exposes_thinking_and_options() {
        let list = list_of(vec![client_model(
            "glm-5.3",
            &["light", "high"],
            Some("high"),
        )]);
        let mut entry = serde_json::json!({ "id": "glm-5.3" });
        annotate_model_entry(&mut entry, "glm-5.3", &list, true);
        assert_eq!(entry["thinking"], "supported");
        assert_eq!(
            entry["reasoning_effort"]["options"],
            serde_json::json!(["light", "high"])
        );
        assert_eq!(entry["reasoning_effort"]["default"], "high");
    }

    /// 没声明档位 ⇒ 只写 `thinking`，**不写** `reasoning_effort`（`[]` 会被读成「支持 0 档」）。
    #[test]
    fn annotate_omits_options_when_nothing_declared() {
        let list = list_of(vec![client_model("seed-evolving", &[], None)]);
        let mut entry = serde_json::json!({ "id": "seed-evolving" });
        annotate_model_entry(&mut entry, "seed-evolving", &list, true);
        assert_eq!(
            entry["thinking"], "unknown",
            "未下发必须是 unknown，不是 unsupported"
        );
        assert!(entry.get("reasoning_effort").is_none());
    }

    /// ★ issue #154 C02：注入开关关闭时 `/v1/models` **不输出档位字段**，
    /// 但 `thinking` 能力声明保留（纯加法）。
    #[test]
    fn annotate_without_advertise_omits_reasoning_effort_but_keeps_thinking() {
        let list = list_of(vec![client_model(
            "glm-5.3",
            &["light", "high"],
            Some("high"),
        )]);
        let mut entry = serde_json::json!({ "id": "glm-5.3" });
        annotate_model_entry(&mut entry, "glm-5.3", &list, false);
        assert_eq!(entry["thinking"], "supported", "能力声明仍可保留");
        assert!(
            entry.get("reasoning_effort").is_none(),
            "开关关闭时不得宣传 reasoning_effort 档位（避免看得见、配了不生效）"
        );
    }

    /// ★ issue #154 C02：声明里精确有 `medium` 时原样保留（大小写以声明为准）。
    #[test]
    fn medium_exact_declared_preserved() {
        let options = declared(&["light", "medium", "high"]);
        assert_eq!(
            map_effort_for_entry("medium", &options, Some("high")),
            Some("medium".into())
        );
        assert_eq!(
            map_effort_for_entry("MEDIUM", &options, Some("high")),
            Some("medium".into())
        );
    }

    /// ★ issue #154 C02：请求 `medium` 但声明无 medium 时，优先用**该条目自己的默认档**，
    /// 不再一律降到 `light`（本机 `["light","high"]` 模型默认多为 `high`）。
    #[test]
    fn medium_without_declaration_uses_entry_default() {
        let options = declared(&["light", "high"]);
        assert_eq!(
            map_effort_for_entry("medium", &options, Some("high")),
            Some("high".into()),
            "条目默认 high ⇒ medium 映射到 high，而不是 rank 最近邻的 light"
        );
        // 默认档不在 options 内（脏数据）⇒ 不采用，回退强度序。
        assert_eq!(
            map_effort_for_entry("medium", &options, Some("extra_high")),
            Some("light".into()),
            "默认档未在声明列表里 ⇒ 回退 rank 最近邻（light）"
        );
        // 条目没有默认档 ⇒ 回退纯强度序（保留改造前行为）。
        assert_eq!(
            map_effort_for_entry("medium", &options, None),
            Some("light".into())
        );
    }

    /// 注入内核带上条目默认档时，`medium` 走条目默认映射并写入 `model_info`。
    #[test]
    fn injection_with_entry_default_maps_medium_to_default() {
        let options = declared(&["light", "high"]);
        let mut object: Map<String, Value> = serde_json::from_value(serde_json::json!({
            "model": "glm-5.3",
            "reasoning_effort": "medium"
        }))
        .unwrap();
        let chosen = inject_effort_level_with_entry(&mut object, &options, Some("high"), true);
        assert_eq!(chosen.as_deref(), Some("high"));
        assert_eq!(object["model_info"]["reasoning_effort_level"], "high");

        // enabled=false 时即使带默认档也一个字节不改。
        let mut off: Map<String, Value> =
            serde_json::from_value(serde_json::json!({ "reasoning_effort": "medium" })).unwrap();
        assert_eq!(
            inject_effort_level_with_entry(&mut off, &options, Some("high"), false),
            None
        );
        assert!(off.get("model_info").is_none());
    }

    /// 注入：只加 `model_info.reasoning_effort_level`，顶层字段与已有子键都不动。
    #[test]
    fn injection_adds_one_field_and_keeps_everything_else() {
        let options = declared(&["light", "high"]);
        let mut object: Map<String, Value> = serde_json::from_value(serde_json::json!({
            "model": "glm-5.3",
            "reasoning_effort": "medium",
            "model_info": { "keep_me": true }
        }))
        .unwrap();
        let chosen = inject_effort_level_with(&mut object, &options, true);
        assert_eq!(chosen.as_deref(), Some("light"));
        assert_eq!(object["model_info"]["reasoning_effort_level"], "light");
        assert_eq!(object["model_info"]["keep_me"], true, "已有子键不得被冲掉");
        assert_eq!(object["reasoning_effort"], "medium", "顶层字段原样保留");
    }

    /// 开关关闭 / 没有 reasoning_effort / 声明为空 ⇒ 一个字节都不改。
    #[test]
    fn injection_is_a_noop_when_not_applicable() {
        let options = declared(&["light", "high"]);
        let mut off: Map<String, Value> =
            serde_json::from_value(serde_json::json!({ "reasoning_effort": "high" })).unwrap();
        assert_eq!(inject_effort_level_with(&mut off, &options, false), None);
        assert!(off.get("model_info").is_none());

        let mut no_field: Map<String, Value> =
            serde_json::from_value(serde_json::json!({ "model": "x" })).unwrap();
        assert_eq!(
            inject_effort_level_with(&mut no_field, &options, true),
            None
        );

        let mut empty: Map<String, Value> =
            serde_json::from_value(serde_json::json!({ "reasoning_effort": "high" })).unwrap();
        assert_eq!(inject_effort_level_with(&mut empty, &[], true), None);
    }

    #[test]
    fn injection_is_off_by_default() {
        // 默认关：环境变量未设置时不得改写任何请求体（这是本模块最重要的行为）。
        if std::env::var(ENV_INJECT).is_err() {
            assert!(!injection_enabled());
        }
    }

    // ---- 默认档注入（BUDDY_SWITCH_TRAE_EFFORT_DEFAULT） ----

    fn object_of(value: serde_json::Value) -> Map<String, Value> {
        serde_json::from_value(value).unwrap()
    }

    /// 开关关 + 配了策略 ⇒ 一个字节都不改。
    #[test]
    fn policy_respects_disabled_switch() {
        let mut object = object_of(serde_json::json!({ "model": "minimax-m4" }));
        let options = declared(&["light", "high", "extra_high"]);
        assert_eq!(
            inject_effort_level_with_policy(
                &mut object,
                &options,
                Some("extra_high"),
                Some("light"),
                false
            ),
            None
        );
        assert!(object.get("model_info").is_none());
    }

    /// 开关开但没配策略、客户端也没带档位 ⇒ 不注入（改造前行为不变）。
    #[test]
    fn no_policy_and_no_client_effort_is_noop() {
        let mut object = object_of(serde_json::json!({ "model": "minimax-m4" }));
        let options = declared(&["light", "high", "extra_high"]);
        assert_eq!(
            inject_effort_level_with_policy(&mut object, &options, Some("extra_high"), None, true),
            None
        );
        assert!(object.get("model_info").is_none());
    }

    /// 客户端静默 + 策略 light ⇒ 注入声明的 light。
    #[test]
    fn policy_light_injected_when_client_silent() {
        let mut object = object_of(serde_json::json!({ "model": "minimax-m4" }));
        let options = declared(&["light", "high", "extra_high"]);
        let chosen = inject_effort_level_with_policy(
            &mut object,
            &options,
            Some("extra_high"),
            Some("light"),
            true,
        );
        assert_eq!(chosen.as_deref(), Some("light"));
        assert_eq!(object["model_info"]["reasoning_effort_level"], "light");
    }

    /// 策略 low（light 的别名）⇒ 按强度序落到声明的 light。
    #[test]
    fn policy_low_alias_maps_to_declared_light() {
        let mut object = object_of(serde_json::json!({ "model": "minimax-m4" }));
        let options = declared(&["light", "high", "extra_high"]);
        let chosen = inject_effort_level_with_policy(
            &mut object,
            &options,
            Some("extra_high"),
            Some("low"),
            true,
        );
        assert_eq!(chosen.as_deref(), Some("light"));
    }

    /// ★ 钉死坑位：策略 medium 按纯强度序落到 light，**不是**条目默认档 extra_high。
    #[test]
    fn policy_medium_stays_low_via_strength_order() {
        let mut object = object_of(serde_json::json!({ "model": "minimax-m4" }));
        let options = declared(&["light", "high", "extra_high"]);
        let chosen = inject_effort_level_with_policy(
            &mut object,
            &options,
            Some("extra_high"),
            Some("medium"),
            true,
        );
        assert_eq!(chosen.as_deref(), Some("light"));
        assert_eq!(object["model_info"]["reasoning_effort_level"], "light");
    }

    /// 客户端带顶层 reasoning_effort=high + 策略 light ⇒ 客户端优先，注入 high。
    #[test]
    fn explicit_toplevel_effort_beats_policy() {
        let mut object = object_of(serde_json::json!({ "reasoning_effort": "high" }));
        let options = declared(&["light", "high", "extra_high"]);
        let chosen = inject_effort_level_with_policy(
            &mut object,
            &options,
            Some("extra_high"),
            Some("light"),
            true,
        );
        assert_eq!(chosen.as_deref(), Some("high"));
        assert_eq!(object["model_info"]["reasoning_effort_level"], "high");
    }

    /// 客户端已塞 model_info.reasoning_effort_level ⇒ 策略不覆盖，原值保留。
    #[test]
    fn client_model_info_effort_not_overwritten_by_policy() {
        let mut object = object_of(serde_json::json!({
            "model_info": { "reasoning_effort_level": "high" }
        }));
        let options = declared(&["light", "high", "extra_high"]);
        assert_eq!(
            inject_effort_level_with_policy(
                &mut object,
                &options,
                Some("extra_high"),
                Some("light"),
                true
            ),
            None
        );
        assert_eq!(object["model_info"]["reasoning_effort_level"], "high");
    }

    /// 声明为空 / 策略档认不出 ⇒ 不注入。
    #[test]
    fn policy_without_declaration_or_unknown_level_is_noop() {
        let mut no_declared = object_of(serde_json::json!({ "model": "minimax-m4" }));
        assert_eq!(
            inject_effort_level_with_policy(&mut no_declared, &[], None, Some("light"), true),
            None
        );
        assert!(no_declared.get("model_info").is_none());

        let mut unknown = object_of(serde_json::json!({ "model": "minimax-m4" }));
        let options = declared(&["light", "high", "extra_high"]);
        assert_eq!(
            inject_effort_level_with_policy(&mut unknown, &options, None, Some("turbo"), true),
            None
        );
        assert!(unknown.get("model_info").is_none());
    }

    /// env 解析：大小写不敏感、脏段忽略、重复取第一个、未命中/空串 ⇒ None。
    #[test]
    fn parse_default_effort_handles_dirty_input() {
        let raw = " Minimax-M4 = light , broken-segment, =high, minimax-m4=high, other=medium";
        assert_eq!(
            parse_default_effort(raw, "minimax-m4").as_deref(),
            Some("light"),
            "大小写不敏感命中且重复取第一个"
        );
        assert_eq!(
            parse_default_effort("a=light,,b=,=x, c = medium ", "b"),
            None
        );
        assert_eq!(parse_default_effort("a=light", "b"), None);
        assert_eq!(parse_default_effort("", "a"), None);
        assert_eq!(parse_default_effort("a=light", ""), None);
    }

    /// ★ 钉死 C02 语义：客户端显式 medium + 条目默认 extra_high + 策略 light ⇒
    /// 注入 **extra_high**（既有路径走 `map_effort_for_entry`）。
    /// 若哪天把策略分支的 `map_effort` 换成 `map_effort_for_entry` 泄露到显式分支，
    /// 或反过来让策略抢了显式档，这个断言会立刻失败。
    #[test]
    fn explicit_medium_still_uses_entry_default_not_policy() {
        let mut object = object_of(serde_json::json!({ "reasoning_effort": "medium" }));
        let options = declared(&["light", "high", "extra_high"]);
        let chosen = inject_effort_level_with_policy(
            &mut object,
            &options,
            Some("extra_high"),
            Some("light"),
            true,
        );
        assert_eq!(chosen.as_deref(), Some("extra_high"));
        assert_eq!(object["model_info"]["reasoning_effort_level"], "extra_high");
    }

    /// ★ `model_info` 被客户端塞成非对象（脏数据）⇒ 不注入，且原值一字节不动
    /// （不能把它替换成对象，也不能猜该放哪）。
    #[test]
    fn dirty_model_info_is_left_untouched() {
        let mut object = object_of(serde_json::json!({ "model_info": "dirty" }));
        let options = declared(&["light", "high", "extra_high"]);
        assert_eq!(
            inject_effort_level_with_policy(
                &mut object,
                &options,
                Some("extra_high"),
                Some("light"),
                true
            ),
            None
        );
        assert_eq!(object["model_info"], "dirty", "脏值必须原样保留");
        assert_eq!(object.len(), 1, "不得新增顶层键");
    }

    /// ★ `model_info.reasoning_effort_level` 是 JSON `null` ⇒ 视为**没塞**，
    /// 策略照常注入（null 是 SDK 常见的字段占位序列化）。
    #[test]
    fn null_model_info_effort_is_treated_as_unset() {
        let mut object = object_of(serde_json::json!({
            "model_info": { "reasoning_effort_level": null, "keep_me": true }
        }));
        let options = declared(&["light", "high", "extra_high"]);
        let chosen = inject_effort_level_with_policy(
            &mut object,
            &options,
            Some("extra_high"),
            Some("light"),
            true,
        );
        assert_eq!(chosen.as_deref(), Some("light"));
        assert_eq!(object["model_info"]["reasoning_effort_level"], "light");
        assert_eq!(object["model_info"]["keep_me"], true, "其它子键不得被冲掉");
    }

    /// ★ 顶层「没表态」统一口径：`null` / `""` / `"  "` / `123`（非字符串）都视为没表态，
    /// 配了策略 ⇒ 三种（四种）都注入策略档（此前空字符串会被判空后静默不注入）。
    #[test]
    fn non_committal_toplevel_effort_falls_back_to_policy() {
        let options = declared(&["light", "high", "extra_high"]);
        for value in [
            serde_json::Value::Null,
            serde_json::json!(""),
            serde_json::json!("   "),
            serde_json::json!(123),
        ] {
            let mut object = object_of(serde_json::json!({ "reasoning_effort": value }));
            let chosen = inject_effort_level_with_policy(
                &mut object,
                &options,
                Some("extra_high"),
                Some("light"),
                true,
            );
            assert_eq!(
                chosen.as_deref(),
                Some("light"),
                "顶层 {value:?} 视为没表态，应注入策略档"
            );
            // 顶层原值原样保留（只做加法）。
            assert_eq!(object["reasoning_effort"], value);
        }
    }

    /// ★ env 未配置时 [`default_effort_for`] 必须返回 `None`（兜底不触发）。
    /// 仿 `injection_is_off_by_default` 写法：先确认 env 未设置再断言，避免并行 env 竞争。
    #[test]
    fn default_effort_for_is_none_when_env_unset() {
        if std::env::var(ENV_DEFAULT_EFFORT).is_err() {
            assert!(default_effort_for("x").is_none());
        }
    }
}
