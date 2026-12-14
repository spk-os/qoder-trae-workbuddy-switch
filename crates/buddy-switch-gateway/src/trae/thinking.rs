//! Trae 思考-only 截断的「救活重试」与「思考精简 system 约束」（默认全关）。
//!
//! ## 背景：思考把输出预算吃满
//!
//! 部分上游模型（如客户端清单默认档为最高档的 `minimax-m4`）在思考上把
//! `TRAE_OUTPUT_TOKEN_CAP` 硬顶吃满：流式响应「正常结束」（`finish_reason=length`，
//! 经 [`super::sse`] 的顶格截断推断）但**正文为零、全是思考** —— 客户端拿到一条
//! 没有产出的截断流。本模块提供两个各自独立、默认关闭的补救机制：
//!
//! 1. **救活重试**（`BUDDY_SWITCH_TRAE_THINKING_RESCUE`）：流式主路径检测到
//!    「length + 无正文 + 有思考」时，网关自动把**同一个请求**以 `light` 档、
//!    **同一个账号**重发一次（最多救一次，救活轮绝不再次 arm）。light 只做
//!    截断兜底，**不是默认思考档** —— 默认档仍由 `BUDDY_SWITCH_TRAE_EFFORT_DEFAULT`
//!    的既有机制（`effort` 模块）决定。救活失败时把第一轮的 `length` 结束帧 + `[DONE]`
//!    补发给客户端（[`super::sse::truncation_tail_lines`]），行为退化为改造前。
//! 2. **思考精简 system 约束**（`BUDDY_SWITCH_TRAE_THINKING_HINT`）：对配置模型的
//!    请求在 system 消息末尾追加一条固定的中文提示（[`THINKING_HINT_TEXT`]），
//!    提醒模型少复核、尽快开始输出正文。纯 prompt 手段，只加不减、幂等。
//!
//! ## 为什么默认关
//!
//! 两条机制都会改变对外的 wire 行为（重发一次请求 / 改写 prompt），而「light 档 +
//! 救活」与「提示词约束」对该类模型的实际效果尚无真机样本。与 `effort` 模块同一
//! 纪律：**先实测再开**。配置模型列表的人须自行确保列表里的模型上游支持 `light` 档
//! （档位词表是模型自己声明的，见 `effort` 模块头）—— 网关**不做清单校验**，
//! 列表里写了不支持的模型，救活轮只会再撞一次同样的截断。

use serde_json::{Map, Value};

/// 救活重试总开关（默认关，理由见模块头）。解析口径与 `effort::injection_enabled` 一致。
pub const ENV_RESCUE: &str = "BUDDY_SWITCH_TRAE_THINKING_RESCUE";

/// 救活重试的模型列表：逗号分隔模型名，大小写不敏感匹配。
///
/// **未设置** → 默认 [`DEFAULT_RESCUE_MODELS`]；已设置 → 逐段 `trim`、忽略空段，
/// 解析结果为空 ⇒ 功能等效关闭。
pub const ENV_RESCUE_MODELS: &str = "BUDDY_SWITCH_TRAE_THINKING_RESCUE_MODELS";

/// 思考精简 system 约束总开关（默认关，理由见模块头）。
pub const ENV_HINT: &str = "BUDDY_SWITCH_TRAE_THINKING_HINT";

/// 思考精简约束的模型列表（口径同 [`ENV_RESCUE_MODELS`]）。
pub const ENV_HINT_MODELS: &str = "BUDDY_SWITCH_TRAE_THINKING_HINT_MODELS";

/// 两个模型列表 env 都**未设置**时的默认列表（公开产品名）。
pub const DEFAULT_RESCUE_MODELS: &[&str] = &["minimax-m4"];

/// 思考精简约束的固定文案（逐字）。
pub const THINKING_HINT_TEXT: &str =
    "思考保持精简：快速确定方案，不反复复核已确定的要点，方案可行即开始输出正文。";

/// 布尔开关解析（与 `effort::injection_enabled` 的口径逐字一致）。
fn parse_bool(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "on" | "true" | "yes"
    )
}

/// 解析逗号分隔的模型名列表：逐段 `trim`、忽略空段（纯内核，可单测）。
///
/// 模型名**原样保留大小写**，大小写不敏感由 [`model_in_list`] 在匹配时处理
/// （与 `effort::parse_default_effort` 同一条纪律）。
pub fn parse_model_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .collect()
}

/// 模型是否命中列表（大小写不敏感；模型名空白 ⇒ 不命中）。
pub fn model_in_list(list: &[String], model: &str) -> bool {
    let model = model.trim();
    !model.is_empty()
        && list
            .iter()
            .any(|entry| entry.trim().eq_ignore_ascii_case(model))
}

/// 「开关 + 模型列表」综合判定（纯内核，可单测）。
///
/// 开关关 / 列表为空 / 模型未命中 ⇒ false。列表为空视为功能等效关闭
/// （env 设成了空串或全是空段时不能让全量模型命中）。
pub fn enabled_for_model(model: &str, enabled: bool, list: &[String]) -> bool {
    enabled && !list.is_empty() && model_in_list(list, model)
}

/// 救活重试对该模型是否生效（env 包装，[`enabled_for_model`] 的 rescue 侧）。
pub fn rescue_enabled_for(model: &str, enabled: bool, list: &[String]) -> bool {
    enabled_for_model(model, enabled, list)
}

/// 思考精简约束对该模型是否生效（env 包装，[`enabled_for_model`] 的 hint 侧）。
pub fn hint_enabled_for(model: &str, enabled: bool, list: &[String]) -> bool {
    enabled_for_model(model, enabled, list)
}

fn env_bool(env: &str) -> bool {
    std::env::var(env)
        .ok()
        .map(|raw| parse_bool(&raw))
        .unwrap_or(false)
}

/// 读模型列表 env：**未设置** → 默认 [`DEFAULT_RESCUE_MODELS`]；已设置 → [`parse_model_list`]。
fn env_model_list(env: &str) -> Vec<String> {
    match std::env::var(env) {
        Err(_) => DEFAULT_RESCUE_MODELS
            .iter()
            .map(|s| s.to_string())
            .collect(),
        Ok(raw) => parse_model_list(&raw),
    }
}

/// 救活总开关（`BUDDY_SWITCH_TRAE_THINKING_RESCUE`）。
pub fn rescue_enabled() -> bool {
    env_bool(ENV_RESCUE)
}

/// 救活模型列表（`BUDDY_SWITCH_TRAE_THINKING_RESCUE_MODELS`）。
pub fn rescue_model_list() -> Vec<String> {
    env_model_list(ENV_RESCUE_MODELS)
}

/// 思考精简总开关（`BUDDY_SWITCH_TRAE_THINKING_HINT`）。
pub fn hint_enabled() -> bool {
    env_bool(ENV_HINT)
}

/// 思考精简模型列表（`BUDDY_SWITCH_TRAE_THINKING_HINT_MODELS`）。
pub fn hint_model_list() -> Vec<String> {
    env_model_list(ENV_HINT_MODELS)
}

/// 流式主路径一次算好的 arm 判定：开关开 + 模型命中列表。
///
/// 调用方（`routes::stream_chat`）对每个请求调一次，结果进 spawn 闭包。
pub fn rescue_armed_for(model: &str) -> bool {
    rescue_enabled_for(model, rescue_enabled(), &rescue_model_list())
}

/// 出站改写时一次算好的 hint 判定：开关开 + 模型命中列表。
pub fn hint_armed_for(model: &str) -> bool {
    hint_enabled_for(model, hint_enabled(), &hint_model_list())
}

/// 在请求体 messages 的**最后一条 system** 上追加思考精简约束（只加不减，幂等）。
///
/// 规则（逐条对应单测）：
/// - `messages` 缺失 / 非数组 ⇒ 整体不动（不猜结构）；
/// - 找不到任何 `role=system` ⇒ 在数组**头部**插入一条 `{"role":"system","content":文案}`；
/// - 最后一条 system 的 `content` 为字符串 ⇒ 末尾追加 `"\n\n" + 文案`；
/// - `content` 为数组 ⇒ 追加一个 `{"type":"text","text":文案}` 元素；
/// - `content` 缺失 / 其它类型 ⇒ **不动该条**（不猜），也不另插新 system；
/// - 幂等：该条 system 的现有文本已含文案 ⇒ 不重复追加。
///
/// 绝不改写用户已有内容。
pub fn append_thinking_hint(object: &mut Map<String, Value>) {
    let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    let Some(message) = messages
        .iter_mut()
        .rev()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("system"))
    else {
        // 无 system：头部插入一条，只含本条约束（绝不改写用户消息）。
        messages.insert(
            0,
            serde_json::json!({ "role": "system", "content": THINKING_HINT_TEXT }),
        );
        return;
    };
    // 幂等：该条 system 现有文本（字符串或数组里的 text part 拼接）已含文案 ⇒ 不加。
    if system_text_of(message).contains(THINKING_HINT_TEXT) {
        return;
    }
    match message.get_mut("content") {
        Some(Value::String(text)) => {
            text.push_str("\n\n");
            text.push_str(THINKING_HINT_TEXT);
        }
        Some(Value::Array(parts)) => {
            parts.push(serde_json::json!({ "type": "text", "text": THINKING_HINT_TEXT }));
        }
        // content 缺失 / 其它类型：不动该条（不猜该放哪）。
        _ => {}
    }
}

/// 一条消息现有的文本（字符串 content 原样；数组 content 取各 part 的 `text` 拼接）。
fn system_text_of(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// 「思考-only 截断」判定（纯内核，可单测）。
///
/// `finish` 必须是 `length`（经顶格截断推断后的最终值）、全程**没有**非空白正文、
/// **有**非空白思考；且 `sent_tool_calls` 为 false —— 本流已向客户端**发出**过完整
/// `tool_calls` 增量时绝不救（DEF-1：第二轮调用 index 从 0 重排，客户端会把两轮
/// arguments 拼到同一个调用上拼坏；残缺未发出的调用不算，那条流仍可救）。
/// 任一条件不满足即 false。
pub fn is_thinking_only_truncation(
    finish: &str,
    saw_content: bool,
    saw_reasoning: bool,
    sent_tool_calls: bool,
) -> bool {
    finish == "length" && !saw_content && saw_reasoning && !sent_tool_calls
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object_of(value: serde_json::Value) -> Map<String, Value> {
        serde_json::from_value(value).unwrap()
    }

    // ---- parse_model_list / model_in_list / enabled_for_model ----

    #[test]
    fn parse_model_list_trims_and_drops_dirty_segments() {
        assert_eq!(
            parse_model_list(" minimax-m4 , , other ,"),
            vec!["minimax-m4".to_string(), "other".to_string()],
            "逐段 trim、忽略空段"
        );
        assert!(parse_model_list("").is_empty(), "空串 ⇒ 空列表（等效关闭）");
        assert!(parse_model_list(" , ,, ").is_empty(), "全是空段 ⇒ 空列表");
        assert_eq!(parse_model_list("a"), vec!["a".to_string()]);
    }

    #[test]
    fn model_in_list_is_case_insensitive_and_rejects_blank() {
        let list = vec!["MiniMax-M4".to_string(), "glm-5.3".to_string()];
        assert!(model_in_list(&list, "minimax-m4"), "大小写不敏感命中");
        assert!(model_in_list(&list, "  MINIMAX-M4  "), "两侧空白不影响命中");
        assert!(model_in_list(&list, "glm-5.3"));
        assert!(!model_in_list(&list, "deepseek-v4.1-flash"));
        assert!(!model_in_list(&list, ""), "空模型名不命中");
        assert!(!model_in_list(&list, "   "));
        assert!(!model_in_list(&[], "minimax-m4"), "空列表不命中");
    }

    #[test]
    fn enabled_for_model_requires_switch_and_list_and_hit() {
        let list = vec!["minimax-m4".to_string()];
        assert!(enabled_for_model("minimax-m4", true, &list));
        assert!(
            !enabled_for_model("minimax-m4", false, &list),
            "开关关 ⇒ 关"
        );
        assert!(!enabled_for_model("other", true, &list), "未命中 ⇒ 关");
        assert!(
            !enabled_for_model("minimax-m4", true, &[]),
            "解析后空列表 ⇒ 等效关闭"
        );
    }

    #[test]
    fn rescue_and_hint_wrappers_agree_with_kernel() {
        let list = vec!["minimax-m4".to_string()];
        assert!(rescue_enabled_for("minimax-m4", true, &list));
        assert!(hint_enabled_for("MINIMAX-M4", true, &list));
        assert!(!hint_enabled_for("minimax-m4", true, &[]));
    }

    // ---- env 包装（仿 effort.rs：先确认 env 未设置再断言，避免并行 env 竞争） ----

    #[test]
    fn switches_default_to_off_and_lists_default_to_minimax_m4() {
        if std::env::var(ENV_RESCUE).is_ok() || std::env::var(ENV_HINT).is_ok() {
            return; // 环境里显式开了开关：默认值断言不适用（RUST_TEST_THREADS=1 下不会互相污染）。
        }
        assert!(!rescue_enabled(), "救活默认关");
        assert!(!hint_enabled(), "思考精简提示默认关");
    }

    #[test]
    fn model_lists_default_to_minimax_m4_when_env_unset() {
        if std::env::var(ENV_RESCUE_MODELS).is_ok() {
            return;
        }
        assert_eq!(rescue_model_list(), vec!["minimax-m4".to_string()]);
        if std::env::var(ENV_HINT_MODELS).is_ok() {
            return;
        }
        assert_eq!(hint_model_list(), vec!["minimax-m4".to_string()]);
    }

    // ---- append_thinking_hint：五态 ----

    /// 字符串 content：末尾追加 `\n\n` + 文案。
    #[test]
    fn hint_appends_to_string_system_content() {
        let mut object = object_of(serde_json::json!({
            "messages": [
                { "role": "system", "content": "你是助手" },
                { "role": "user", "content": "写个爬虫" }
            ]
        }));
        append_thinking_hint(&mut object);
        assert_eq!(
            object["messages"][0]["content"],
            format!("你是助手\n\n{THINKING_HINT_TEXT}"),
            "追加在最后一条 system 的字符串末尾，用户消息不动"
        );
        assert_eq!(object["messages"][1]["content"], "写个爬虫");
    }

    /// 数组 content：追加一个 text part 元素。
    #[test]
    fn hint_appends_text_part_to_array_system_content() {
        let mut object = object_of(serde_json::json!({
            "messages": [
                { "role": "system", "content": [
                    { "type": "text", "text": "规则 A" },
                    { "type": "text", "text": "规则 B" }
                ]}
            ]
        }));
        append_thinking_hint(&mut object);
        let parts = object["messages"][0]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 3, "只追加一个元素，不冲掉已有 part");
        assert_eq!(parts[0]["text"], "规则 A");
        assert_eq!(
            parts[2],
            serde_json::json!({ "type": "text", "text": THINKING_HINT_TEXT })
        );
    }

    /// 无 system ⇒ 头部插入一条只含文案的 system。
    #[test]
    fn hint_inserts_system_at_head_when_missing() {
        let mut object = object_of(serde_json::json!({
            "messages": [
                { "role": "user", "content": "你好" }
            ]
        }));
        append_thinking_hint(&mut object);
        let messages = object["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(
            messages[0],
            serde_json::json!({ "role": "system", "content": THINKING_HINT_TEXT })
        );
        assert_eq!(messages[1]["role"], "user");
    }

    /// messages 缺失 / 非数组 ⇒ 整体不动。
    #[test]
    fn hint_is_noop_without_messages_array() {
        let mut missing = object_of(serde_json::json!({ "model": "minimax-m4" }));
        append_thinking_hint(&mut missing);
        assert_eq!(missing.len(), 1, "不得新增任何键");

        let mut dirty = object_of(serde_json::json!({ "messages": "dirty" }));
        append_thinking_hint(&mut dirty);
        assert_eq!(dirty["messages"], "dirty", "非数组 messages 原样保留");
    }

    /// 幂等：system 文本已含文案 ⇒ 不重复追加（字符串与数组两种形态都验）。
    #[test]
    fn hint_is_idempotent() {
        let mut string_form = object_of(serde_json::json!({
            "messages": [
                { "role": "system", "content": format!("前缀\n\n{THINKING_HINT_TEXT}") }
            ]
        }));
        append_thinking_hint(&mut string_form);
        assert_eq!(
            string_form["messages"][0]["content"],
            format!("前缀\n\n{THINKING_HINT_TEXT}"),
            "字符串形态不重复追加"
        );

        let mut array_form = object_of(serde_json::json!({
            "messages": [
                { "role": "system", "content": [{ "type": "text", "text": THINKING_HINT_TEXT }] }
            ]
        }));
        append_thinking_hint(&mut array_form);
        let parts = array_form["messages"][0]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 1, "数组形态不重复追加");
    }

    /// 最后一条 system 是数组、更早的 system 是字符串 ⇒ 只动最后一条。
    #[test]
    fn hint_targets_the_last_system_message_only() {
        let mut object = object_of(serde_json::json!({
            "messages": [
                { "role": "system", "content": "早期 system" },
                { "role": "user", "content": "hi" },
                { "role": "system", "content": "收尾 system" }
            ]
        }));
        append_thinking_hint(&mut object);
        assert_eq!(
            object["messages"][0]["content"], "早期 system",
            "早期条目不动"
        );
        assert_eq!(
            object["messages"][2]["content"],
            format!("收尾 system\n\n{THINKING_HINT_TEXT}")
        );
    }

    /// content 缺失 / 非字符串非数组 ⇒ 不动该条，也不另插新 system。
    #[test]
    fn hint_leaves_system_with_missing_or_dirty_content_alone() {
        let mut missing = object_of(serde_json::json!({
            "messages": [{ "role": "system" }, { "role": "user", "content": "hi" }]
        }));
        append_thinking_hint(&mut missing);
        assert!(
            missing["messages"][0].get("content").is_none(),
            "content 缺失的 system 不动、不猜"
        );
        assert_eq!(
            missing["messages"].as_array().unwrap().len(),
            2,
            "不另插新 system"
        );

        let mut dirty = object_of(serde_json::json!({
            "messages": [{ "role": "system", "content": 42 }]
        }));
        append_thinking_hint(&mut dirty);
        assert_eq!(dirty["messages"][0]["content"], 42, "脏类型原样保留");
    }

    // ---- is_thinking_only_truncation 真值表 ----

    #[test]
    fn thinking_only_truncation_truth_table() {
        // length + 无正文 + 有思考 + 未发出调用 = true（唯一的救活形态）。
        assert!(is_thinking_only_truncation("length", false, true, false));
        // 有正文 ⇒ 不是思考-only（模型确实输出了，不救）。
        assert!(!is_thinking_only_truncation("length", true, true, false));
        // 无思考 ⇒ 空流另有含义（上游故障域），不在本机制职责内。
        assert!(!is_thinking_only_truncation("length", false, false, false));
        // 已发出完整 tool_calls ⇒ 绝不救（DEF-1：第二轮 index 归零拼坏 arguments）。
        assert!(!is_thinking_only_truncation("length", false, true, true));
        // finish 不是 length（stop / tool_calls / 空）⇒ 不救。
        assert!(!is_thinking_only_truncation("stop", false, true, false));
        assert!(!is_thinking_only_truncation("", false, true, false));
        assert!(!is_thinking_only_truncation(
            "tool_calls",
            false,
            true,
            false
        ));
    }
}
