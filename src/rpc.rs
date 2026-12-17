//! 极简 JSON-RPC 客户端。
//!
//! “连接一个区块链网络”本质上就是：向该网络某个节点的 RPC 地址
//! 发 POST 请求，请求体是一个 JSON 对象，形如
//! `{"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]}`。
//! 所有 EVM 兼容链都讲这套协议，所以这一个客户端能连所有网络。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// 一条 RPC 调用记录，用于界面上的“RPC 日志”面板
#[derive(Clone)]
pub struct RpcLog {
    /// UTC 时间，形如 12:03:45
    pub time: String,
    pub method: String,
    /// 实际发出的请求体（已格式化）
    pub request: String,
    /// 收到的响应体（已格式化）；网络不通时是错误说明
    pub response: String,
    pub ok: bool,
}

/// 可克隆的 JSON-RPC 客户端，每次调用都会记入共享的日志
#[derive(Clone)]
pub struct RpcClient {
    http: reqwest::Client,
    rpc_url: String,
    /// 请求编号，每个请求递增，用来对应请求和响应
    next_id: Arc<AtomicU64>,
    log: Arc<Mutex<Vec<RpcLog>>>,
}

/// 一次 HTTP 往返的原始结果
struct Raw {
    /// HTTP 成功、JSON 合法、且节点没有返回 error 字段
    ok: bool,
    /// 给人看的响应内容
    body: String,
    /// `result` 字段的内容
    result: Option<Value>,
}

impl RpcClient {
    pub fn new(rpc_url: String) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("构建 HTTP 客户端");
        Self {
            http,
            rpc_url,
            next_id: Arc::new(AtomicU64::new(1)),
            log: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn rpc_url(&self) -> &str {
        &self.rpc_url
    }

    /// 调用一个 RPC 方法。返回 `result` 字段；无论成败都会记一条日志。
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let raw = self.send(method, &request).await;

        let outcome = match raw.result {
            Some(value) => Ok(value),
            None => Err(raw.body.clone()),
        };
        self.log.lock().unwrap().push(RpcLog {
            time: utc_clock_time(),
            method: method.to_string(),
            request: pretty(&request),
            response: raw.body,
            ok: raw.ok,
        });
        outcome
    }

    /// 取走目前积累的日志（取走后清空），界面每帧调用一次
    pub fn take_logs(&self) -> Vec<RpcLog> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }

    async fn send(&self, method: &str, request: &Value) -> Raw {
        let response = self
            .http
            .post(&self.rpc_url)
            .json(request)
            .send()
            .await;
        let response = match response {
            Ok(r) => r,
            Err(e) => return Raw::failed(format!("请求发送失败（{method}）：{e}")),
        };

        let status = response.status();
        let text = match response.text().await {
            Ok(t) => t,
            Err(e) => return Raw::failed(format!("读取响应失败（{method}）：{e}")),
        };
        // 有的公共节点会返回 401/429 之类的纯文本错误，这里单独提示
        if !status.is_success() {
            return Raw::failed(format!("HTTP {status}：{}", truncate(&text, 300)));
        }

        let value: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => {
                return Raw::failed(format!("响应不是合法 JSON：{}", truncate(&text, 300)));
            }
        };
        let body = pretty(&value);

        // JSON-RPC 的错误藏在响应体的 error 字段里
        if let Some(error) = value.get("error").filter(|e| !e.is_null()) {
            return Raw {
                ok: false,
                body,
                result: None,
            }
            .with_error(format!("节点返回错误：{}", pretty(error)));
        }
        match value.get("result") {
            Some(result) => Raw {
                ok: true,
                body,
                result: Some(result.clone()),
            },
            None => Raw::failed(format!("响应里没有 result 字段：{}", truncate(&text, 300))),
        }
    }
}

impl Raw {
    fn failed(message: String) -> Self {
        Self {
            ok: false,
            body: message,
            result: None,
        }
    }

    /// 在已格式化的响应体前面加上一句错误说明
    fn with_error(self, message: String) -> Self {
        Self {
            ok: self.ok,
            body: format!("{message}\n\n{}", self.body),
            result: self.result,
        }
    }
}

/// 格式化成带缩进的 JSON，方便阅读
fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

/// 过长的文本只保留开头部分
fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max).collect();
    format!("{head}…（已截断）")
}

/// 当前 UTC 时间，格式 HH:MM:SS
fn utc_clock_time() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (h, m, s) = ((secs / 3600) % 24, (secs / 60) % 60, secs % 60);
    format!("{h:02}:{m:02}:{s:02}")
}
