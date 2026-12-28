//! 厂商线格式差异（Anthropic Messages / Gemini generateContent）。
//!
//! 这里**只做请求映射**：拼 URL、拼请求头、拼请求体，然后交给
//! `zhuo_llm::stream_wire` 统一传输与解析。所以本模块没有 reqwest、没有流状态机、
//! 没有 async trait —— 以前那套「每个 provider 自带一份 HTTP 客户端 + 流解析」
//! 会变成修了一边漏一边（见 `docs/架构方案.md` 第 2.1 节「zhuo-memory 不依赖 zhuo-llm」）。
//!
//! 新增厂商：写一个 `fn request(...) -> VendorRequest`，再给 `zhuo_llm::Wire` 加一个解析分支。

use serde_json::Value;
use zhuo_llm::{Msg, Wire};

use crate::config::ConnectionSettings;

mod anthropic;
mod google;

/// 已经把厂商差异折叠完毕的一次请求：发到哪、带什么头、发什么体、按哪种线格式解析。
pub struct VendorRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
    pub wire: Wire,
}

impl VendorRequest {
    /// 转成传输层请求。云端厂商一律不走系统代理（与旧行为一致）。
    pub fn into_wire(self) -> zhuo_llm::WireRequest<'static> {
        zhuo_llm::WireRequest {
            url: self.url,
            headers: self.headers,
            body: self.body,
            wire: self.wire,
            dump_path: None,
            first_token_timeout: None,
            no_proxy: true,
        }
    }
}

/// 只有线格式与 OpenAI 不同的厂商才需要适配器。
/// 返回 `None` 表示「走统一传输层」——ollama / openai / custom / deepseek / moonshot
/// 全是 OpenAI 形状，不该再分叉。
pub fn vendor_request(
    provider: &str,
    connection: &ConnectionSettings,
    model: &str,
    messages: &[Msg],
    stop: Option<Vec<String>>,
) -> Option<VendorRequest> {
    match provider {
        "anthropic" => Some(anthropic::request(connection, model, messages, stop)),
        "google" => Some(google::request(connection, model, messages, stop)),
        _ => None,
    }
}
