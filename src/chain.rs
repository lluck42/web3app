//! 区块链网络的定义：内置网络列表，以及用户自己添加的网络的保存与读取。
//!
//! 一个“网络”在这里只需要两样东西：名字和 RPC 地址。
//! 不同链的区别全在 RPC 地址上，通信协议是一样的。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Network {
    pub name: String,
    pub rpc_url: String,
}

/// 内置网络。都选的是无需注册、不需要 API key 的公共 RPC 节点。
/// 公共节点有速率限制，自己用可以换成 Alchemy、Infura 等服务商给的专属地址。
pub fn builtin_networks() -> Vec<Network> {
    vec![
        net("Ethereum 主网", "https://ethereum-rpc.publicnode.com"),
        net("Sepolia 测试网", "https://ethereum-sepolia-rpc.publicnode.com"),
        net("Polygon", "https://polygon-bor-rpc.publicnode.com"),
        net("Arbitrum One", "https://arbitrum-one-rpc.publicnode.com"),
        net("Base", "https://base-rpc.publicnode.com"),
        // 本地开发链。需要先运行 `anvil`（属于 Foundry 工具包）才会连得上。
        net("本地 Anvil", "http://127.0.0.1:8545"),
    ]
}

fn net(name: &str, rpc_url: &str) -> Network {
    Network {
        name: name.to_string(),
        rpc_url: rpc_url.to_string(),
    }
}

/// 读取用户自定义的网络列表。文件不存在或内容损坏时返回空列表。
pub fn load_custom() -> Vec<Network> {
    let path = match config_path() {
        Ok(p) => p,
        Err(_) => return Vec::new(),
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

/// 把用户自定义的网络列表写入配置文件
pub fn save_custom(networks: &[Network]) -> Result<(), String> {
    let path = config_path()?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("无法创建配置目录：{e}"))?;
    }
    let text = serde_json::to_string_pretty(networks).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| format!("无法写入 {}：{e}", path.display()))
}

/// 配置文件位置：<系统配置目录>/web3app/networks.json
fn config_path() -> Result<PathBuf, String> {
    let base = dirs::config_dir().ok_or_else(|| "找不到系统配置目录".to_string())?;
    Ok(base.join("web3app").join("networks.json"))
}
