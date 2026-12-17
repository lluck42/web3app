//! 应用状态与界面布局。
//!
//! 界面线程从不直接做网络请求：每次请求都交给 tokio 后台执行，
//! 结果通过 channel 送回来，界面每帧取一次并更新显示，
//! 所以无论网络多慢，窗口都不会卡住。

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use egui::{Color32, RichText};
use serde_json::{Value, json};
use tokio::sync::mpsc::{Sender, UnboundedReceiver, unbounded_channel};

use crate::chain::{Network, builtin_networks, load_custom, save_custom};
use crate::rpc::{RpcClient, RpcLog};
use crate::units;

/// 连接后自动刷新区块高度的间隔
const POLL_INTERVAL: Duration = Duration::from_secs(5);
/// 日志面板最多保留的条数
const MAX_LOGS: usize = 200;
/// 日志面板里单条请求/响应最多显示的字符数
const MAX_LOG_CHARS: usize = 20_000;
/// 查询区的原始 JSON 最多显示的字符数（完整内容看右侧日志）
const MAX_RAW_CHARS: usize = 4000;

const GREEN: Color32 = Color32::from_rgb(0x2e, 0x7d, 0x32);
const RED: Color32 = Color32::from_rgb(0xc6, 0x28, 0x28);
const GRAY: Color32 = Color32::from_rgb(0x66, 0x66, 0x66);

/// 一次请求的类别：对应一个 RPC 方法，也对应界面上的一个查询区块
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    ChainId,
    BlockNumber,
    Balance,
    Nonce,
    Code,
    Tx,
    Receipt,
    Block,
}

impl Kind {
    fn method(self) -> &'static str {
        match self {
            Kind::ChainId => "eth_chainId",
            Kind::BlockNumber => "eth_blockNumber",
            Kind::Balance => "eth_getBalance",
            Kind::Nonce => "eth_getTransactionCount",
            Kind::Code => "eth_getCode",
            Kind::Tx => "eth_getTransactionByHash",
            Kind::Receipt => "eth_getTransactionReceipt",
            Kind::Block => "eth_getBlockByNumber",
        }
    }
}

/// 与当前网络的连接状态
#[derive(Debug, PartialEq)]
enum Conn {
    Idle,
    Connecting,
    Online { chain_id: u128, block: u128 },
    Failed(String),
}

/// 后台任务送回的结果：哪类请求、结果如何
type Reply = (Kind, Result<Value, String>);

pub struct App {
    runtime: tokio::runtime::Runtime,
    reply_tx: Sender<Reply>,
    rx: UnboundedReceiver<Reply>,
    /// 界面每帧刷新它；后台任务完成后用它唤醒界面重绘
    ctx: egui::Context,
    networks: Vec<Network>,
    custom: Vec<Network>,
    /// 当前选中的网络在“内置 + 自定义”合并列表里的下标
    selected: Option<usize>,
    client: Option<RpcClient>,
    conn: Conn,
    /// 已发出、还没回来的请求
    inflight: HashSet<Kind>,
    results: HashMap<Kind, Result<Value, String>>,
    /// 自动刷新区块高度失败时的提示（不影响已连接状态）
    poll_error: Option<String>,
    next_poll: Option<Instant>,
    addr_input: String,
    tx_input: String,
    block_input: String,
    /// RPC 日志，最新的在最前面；数字是保持折叠状态用的稳定编号
    logs: Vec<(u64, RpcLog)>,
    log_seq: u64,
    new_name: String,
    new_url: String,
    custom_error: Option<String>,
    // 单位换算工具的输入
    hex_in: String,
    dec_in: String,
    wei_in: String,
    eth_in: String,
}

impl App {
    pub fn new() -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("启动后台任务运行时");
        let (reply_tx, rx) = unbounded_channel();
        Self {
            runtime,
            reply_tx,
            rx,
            ctx: egui::Context::default(),
            networks: builtin_networks(),
            custom: load_custom(),
            selected: None,
            client: None,
            conn: Conn::Idle,
            inflight: HashSet::new(),
            results: HashMap::new(),
            poll_error: None,
            next_poll: None,
            addr_input: String::new(),
            tx_input: String::new(),
            block_input: String::new(),
            logs: Vec::new(),
            log_seq: 0,
            new_name: String::new(),
            new_url: String::new(),
            custom_error: None,
            hex_in: String::new(),
            dec_in: String::new(),
            wei_in: String::new(),
            eth_in: String::new(),
        }
    }

    /// 内置 + 自定义的合并列表
    fn all_networks(&self) -> Vec<Network> {
        self.networks.iter().chain(&self.custom).cloned().collect()
    }

    /// 切换到某个网络：新建客户端，并发起最初的两个请求
    fn select(&mut self, index: usize) {
        let Some(network) = self.all_networks().get(index) else {
            return;
        };
        self.selected = Some(index);
        self.client = Some(RpcClient::new(network.rpc_url.clone()));
        self.conn = Conn::Connecting;
        self.results.clear();
        self.inflight.clear();
        self.poll_error = None;
        self.next_poll = None;
        for kind in [Kind::ChainId, Kind::BlockNumber] {
            self.call(kind, json!([]));
        }
    }

    /// 发起一个请求：交给后台执行，完成后唤醒界面
    fn call(&mut self, kind: Kind, params: Value) {
        let Some(client) = self.client.clone() else {
            return;
        };
        // 同一类请求没回来之前不重复发送
        if !self.inflight.insert(kind) {
            return;
        }
        let tx = self.reply_tx.clone();
        let ctx = self.ctx.clone();
        self.runtime.spawn(async move {
            let result = client.call(kind.method(), params).await;
            let _ = tx.send((kind, result));
            ctx.request_repaint();
        });
    }

    /// 查询失败时，把错误直接当作结果显示出来（不发请求）
    fn show_input_error(&mut self, message: String, kinds: impl IntoIterator<Item = Kind>) {
        for kind in kinds {
            self.results.insert(kind, Err(message.clone()));
        }
    }

    /// 处理后台送回的一个结果
    fn on_reply(&mut self, kind: Kind, result: Result<Value, String>) {
        self.inflight.remove(&kind);
        self.results.insert(kind, result);

        let error = self.results[&kind].as_ref().err().cloned();
        let new_block = self.latest_block();
        match &mut self.conn {
            // 正在连接：两个请求都成功才进入“已连接”，任一失败就报错
            Conn::Connecting => {
                if let Some(message) = error {
                    self.conn = Conn::Failed(message);
                } else {
                    self.try_online();
                }
            }
            // 已连接：区块高度的定时刷新
            Conn::Online { block, .. } if kind == Kind::BlockNumber => {
                match new_block {
                    Some(value) => {
                        *block = value;
                        self.poll_error = None;
                    }
                    // 本次刷新失败：保留旧高度，只在状态栏提示
                    None => {
                        self.poll_error = Some(error.unwrap_or_else(|| "节点返回的区块高度格式不对".into()))
                    }
                }
            }
            _ => {}
        }
        if matches!(self.conn, Conn::Online { .. }) {
            self.next_poll = Some(Instant::now() + POLL_INTERVAL);
        }
    }

    /// 从结果里读出最新的区块高度
    fn latest_block(&self) -> Option<u128> {
        let value = self.results.get(&Kind::BlockNumber)?.as_ref().ok()?;
        units::hex_to_u128(value.as_str()?).ok()
    }

    /// 连接中的两个请求都回来了且都成功时，进入“已连接”
    fn try_online(&mut self) {
        let (Some(chain_value), Some(block_value)) = (
            self.results.get(&Kind::ChainId),
            self.results.get(&Kind::BlockNumber),
        ) else {
            return;
        };
        let (Ok(chain_value), Ok(block_value)) = (chain_value, block_value) else {
            return;
        };
        let parsed = (
            units::hex_to_u128(chain_value.as_str().unwrap_or("")),
            units::hex_to_u128(block_value.as_str().unwrap_or("")),
        );
        match parsed {
            (Ok(chain_id), Ok(block)) => self.conn = Conn::Online { chain_id, block },
            _ => self.conn = Conn::Failed("节点返回的 chainId / blockNumber 格式不对".to_string()),
        }
    }

    fn add_network(&mut self, network: Network) -> Result<(), String> {
        if network.name.is_empty() {
            return Err("请填写名字".into());
        }
        if !network.rpc_url.starts_with("http://") && !network.rpc_url.starts_with("https://") {
            return Err("RPC 地址需要以 http:// 或 https:// 开头".into());
        }
        if self.all_networks().iter().any(|n| n.rpc_url == network.rpc_url) {
            return Err("这个 RPC 地址已经在列表里了".into());
        }
        self.custom.push(network);
        save_custom(&self.custom).map_err(|e| {
            self.custom.pop(); // 保存失败就撤销
            e
        })
    }

    fn remove_network(&mut self, custom_index: usize) {
        self.custom.remove(custom_index);
        if let Err(message) = save_custom(&self.custom) {
            self.custom_error = Some(message);
        }
        // 下标变了，干脆取消选中，回到未连接状态
        self.selected = None;
        self.client = None;
        self.conn = Conn::Idle;
        self.results.clear();
        self.inflight.clear();
        self.next_poll = None;
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // 关窗口时如果还有请求没回来，不干等，最多等 200 毫秒
        self.runtime.shutdown_timeout(Duration::from_millis(200));
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.ctx = ctx.clone();

        // 1. 取回后台结果
        while let Ok((kind, result)) = self.rx.try_recv() {
            self.on_reply(kind, result);
        }
        // 2. 取回 RPC 日志
        if let Some(client) = &self.client {
            for log in client.take_logs().into_iter().rev() {
                self.logs.insert(0, (self.log_seq, log));
                self.log_seq += 1;
            }
        }
        self.logs.truncate(MAX_LOGS);
        // 3. 到时间就刷新区块高度
        if let (Conn::Online { .. }, Some(at)) = (&self.conn, self.next_poll) {
            if Instant::now() >= at {
                self.call(Kind::BlockNumber, json!([]));
            }
        }
        if matches!(self.conn, Conn::Online { .. }) || !self.inflight.is_empty() {
            // 定时唤醒界面，保证到点能发起下一次刷新
            ctx.request_repaint_after(Duration::from_millis(500));
        }

        // 4. 画界面
        self.show_network_panel(ctx);
        self.show_log_panel(ctx);
        self.show_status_bar(ctx);
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                let online = matches!(self.conn, Conn::Online { .. });
                ui.add_space(6.0);
                self.show_account_query(ui, online);
                ui.separator();
                self.show_tx_query(ui, online);
                ui.separator();
                self.show_block_query(ui, online);
                ui.separator();
                self.show_unit_tool(ui);
            });
        });
    }
}

// ---------- 各个面板 ----------

impl App {
    /// 左侧：网络列表
    fn show_network_panel(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("networks")
            .resizable(true)
            .default_width(240.0)
            .width_range(180.0..=360.0)
            .show(ctx, |ui| {
                ui.add_space(6.0);
                ui.heading("网络");
                ui.label(RichText::new("内置").strong().color(GRAY));
                let all = self.all_networks();
                let builtin_count = self.networks.len();
                let mut to_remove = None;
                let mut to_select = None;
                for (index, network) in all.iter().enumerate() {
                    if index == builtin_count {
                        ui.add_space(10.0);
                        ui.label(RichText::new("自定义").strong().color(GRAY));
                    }
                    ui.horizontal(|ui| {
                        let response = ui.selectable_label(self.selected == Some(index), &network.name);
                        if response.clicked() {
                            to_select = Some(index);
                        }
                        response.on_hover_text(&network.rpc_url);
                        if index >= builtin_count && ui.small_button("×").clicked() {
                            to_remove = Some(index - builtin_count);
                        }
                    });
                }
                // 界面绘制期间不改自身状态，收集完再统一处理
                if let Some(index) = to_select {
                    self.select(index);
                }
                if let Some(index) = to_remove {
                    self.remove_network(index);
                }
                ui.add_space(12.0);
                ui.separator();
                self.show_add_network(ui);
            });
    }

    /// 右侧：RPC 日志
    fn show_log_panel(&mut self, ctx: &egui::Context) {
        egui::SidePanel::right("rpc_log")
            .resizable(true)
            .default_width(430.0)
            .width_range(300.0..=700.0)
            .show(ctx, |ui| {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.heading("RPC 日志");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("清空").clicked() {
                            self.logs.clear();
                        }
                    });
                });
                ui.label(
                    RichText::new("实际发出的每个请求和收到的响应，最新的在最上面（时间为 UTC）")
                        .small()
                        .color(GRAY),
                );
                egui::ScrollArea::vertical().show(ui, |ui| {
                    if self.logs.is_empty() {
                        ui.label("还没有请求。先在左边选一个网络。");
                    }
                    for (seq, log) in &self.logs {
                        let (status, color) = if log.ok { ("成功", GREEN) } else { ("失败", RED) };
                        let title = format!("{}  {}  {status}", log.time, log.method);
                        egui::CollapsingHeader::new(RichText::new(title).color(color))
                            .id_salt(("rpc_log", *seq))
                            .show(ui, |ui| {
                                ui.label(RichText::new("请求").strong());
                                code_block(ui, &log.request);
                                ui.add_space(4.0);
                                ui.label(RichText::new("响应").strong());
                                code_block(ui, &log.response);
                            });
                    }
                });
            });
    }

    /// 底部：连接状态
    fn show_status_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            let mut retry = false;
            ui.horizontal(|ui| {
                let name = self
                    .selected
                    .and_then(|i| self.all_networks().get(i).map(|n| n.name.clone()))
                    .unwrap_or_default();
                ui.label(RichText::new(name).strong());
                ui.separator();
                match &self.conn {
                    Conn::Idle => {
                        ui.label("未连接");
                    }
                    Conn::Connecting => {
                        ui.spinner();
                        ui.label("连接中…");
                    }
                    Conn::Online { chain_id, block } => {
                        ui.label(RichText::new("已连接").color(GREEN));
                        ui.label(format!("链 ID {chain_id}"));
                        ui.label(format!("当前区块 {block}"));
                        if let Some(error) = &self.poll_error {
                            ui.label(RichText::new(format!("刷新失败：{error}")).color(RED));
                        }
                    }
                    Conn::Failed(message) => {
                        ui.label(RichText::new("连接失败").color(RED));
                        ui.label(message);
                        retry = ui.small_button("重试").clicked();
                    }
                }
            });
            if retry {
                if let Some(index) = self.selected {
                    self.select(index);
                }
            }
        });
    }

    /// 地址查询：余额、交易计数、是不是合约
    fn show_account_query(&mut self, ui: &mut egui::Ui, online: bool) {
        ui.heading("地址");
        ui.label(RichText::new("查一个账户的余额、交易计数、是不是合约").small().color(GRAY));
        let (_, clicked) = input_row(ui, &mut self.addr_input, "0x 开头的 42 位地址", "查询", online);
        if clicked {
            match validate_address(&self.addr_input) {
                Ok(address) => {
                    for kind in [Kind::Balance, Kind::Nonce, Kind::Code] {
                        self.call(kind, json!([address, "latest"]));
                    }
                }
                Err(message) => self.show_input_error(message, [Kind::Balance, Kind::Nonce, Kind::Code]),
            }
        }
        egui::Grid::new("account")
            .num_columns(2)
            .spacing([24.0, 8.0])
            .show(ui, |ui| {
                ui.label("余额");
                self.show_cell(ui, Kind::Balance, |ui, value| {
                    match hex_quantity(value) {
                        Some(wei) => {
                            ui.vertical(|ui| {
                                ui.label(RichText::new(format!("{} ETH", units::wei_to_ether(wei))).strong());
                                ui.label(RichText::new(format!("= {wei} Wei")).small().color(GRAY));
                            });
                        }
                        None => ui.label(unparsable(value)),
                    }
                });
                ui.end_row();
                ui.label("交易计数");
                self.show_cell(ui, Kind::Nonce, |ui, value| match hex_quantity(value) {
                    Some(nonce) => ui.label(nonce.to_string()),
                    None => ui.label(unparsable(value)),
                });
                ui.end_row();
                ui.label("合约代码");
                self.show_cell(ui, Kind::Code, |ui, value| {
                    let code = value.as_str().unwrap_or_default();
                    if code == "0x" {
                        ui.label("无（普通账户）");
                    } else {
                        let bytes = code.len().saturating_sub(2) / 2;
                        ui.label(format!("有，{bytes} 字节（是个合约）"));
                    }
                });
                ui.end_row();
            });
    }

    /// 交易查询：交易内容 + 回执
    fn show_tx_query(&mut self, ui: &mut egui::Ui, online: bool) {
        ui.heading("交易");
        ui.label(RichText::new("按交易哈希查交易内容，以及它上链后的执行结果").small().color(GRAY));
        let (_, clicked) = input_row(ui, &mut self.tx_input, "0x 开头的 66 位交易哈希", "查询", online);
        if clicked {
            match validate_hex(&self.tx_input, 66, "交易哈希") {
                Ok(hash) => {
                    self.call(Kind::Tx, json!([hash]));
                    self.call(Kind::Receipt, json!([hash]));
                }
                Err(message) => self.show_input_error(message, [Kind::Tx, Kind::Receipt]),
            }
        }
        ui.label(RichText::new("交易内容").strong());
        self.show_cell(ui, Kind::Tx, |ui, value| {
            fields(ui, tx_fields(value));
            raw_json(ui, "tx", value);
        });
        ui.add_space(8.0);
        ui.label(RichText::new("交易回执").strong());
        self.show_cell(ui, Kind::Receipt, |ui, value| {
            fields(ui, receipt_fields(value));
            raw_json(ui, "receipt", value);
        });
    }

    /// 区块查询
    fn show_block_query(&mut self, ui: &mut egui::Ui, online: bool) {
        ui.heading("区块");
        ui.label(RichText::new("按高度查区块。当前最新高度见底部状态栏").small().color(GRAY));
        let (_, clicked) = input_row(ui, &mut self.block_input, "十进制区块高度，留空表示最新", "查询", online);
        if clicked {
            match block_tag(&self.block_input) {
                Ok(tag) => self.call(Kind::Block, json!([tag, false])),
                Err(message) => self.show_input_error(message, [Kind::Block]),
            }
        }
        self.show_cell(ui, Kind::Block, |ui, value| {
            fields(ui, block_fields(value));
            // 交易哈希列表
            let txs: Vec<&str> = value["transactions"]
                .as_array()
                .map(|list| list.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let shown = txs.iter().take(10).map(|s| format!("  {s}")).collect::<Vec<_>>().join("\n");
            let mut more = String::new();
            if txs.len() > 10 {
                more = format!("\n  … 共 {} 条", txs.len());
            }
            code_block(ui, &format!("这个区块里的交易（{} 笔）：\n{shown}{more}", txs.len()));
            raw_json(ui, "block", value);
        });
    }

    /// 单位换算工具
    fn show_unit_tool(&mut self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new("单位换算工具")
            .id_salt("unit_tool")
            .default_open(false)
            .show(ui, |ui| {
                egui::Grid::new("units")
                    .num_columns(3)
                    .spacing([16.0, 8.0])
                    .striped(true)
                    .show(ui, |ui| {
                        ui.label("十六进制数量");
                        ui.text_edit_singleline(&mut self.hex_in);
                        ui.label(outcome(units::hex_to_u128(&self.hex_in).map(|n| n.to_string())));
                        ui.end_row();

                        ui.label("十进制整数");
                        ui.text_edit_singleline(&mut self.dec_in);
                        ui.label(outcome(
                            self.dec_in.trim().parse::<u128>().map(units::u128_to_hex),
                        ));
                        ui.end_row();

                        ui.label("Wei");
                        ui.text_edit_singleline(&mut self.wei_in);
                        ui.label(outcome(
                            self.wei_in.trim().parse::<u128>().map(units::wei_to_ether),
                        ));
                        ui.label("← Ether");
                        ui.end_row();

                        ui.label("Ether");
                        ui.text_edit_singleline(&mut self.eth_in);
                        ui.label(outcome(units::ether_to_wei(&self.eth_in).map(|n| n.to_string())));
                        ui.label("← Wei");
                        ui.end_row();
                    });
                ui.label(RichText::new("输入后立即换算。1 Ether = 10¹⁸ Wei；JSON-RPC 里的数量都是十六进制、金额都是 Wei").small().color(GRAY));
            });
    }

    /// 添加自定义网络
    fn show_add_network(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("添加自定义网络").strong());
        ui.horizontal(|ui| {
            ui.label("名字");
            ui.add(
                egui::TextEdit::singleline(&mut self.new_name)
                    .desired_width(f32::INFINITY)
                    .hint_text("例如 我的节点"),
            );
        });
        ui.horizontal(|ui| {
            ui.label("RPC 地址");
            ui.add(
                egui::TextEdit::singleline(&mut self.new_url)
                    .desired_width(f32::INFINITY)
                    .hint_text("https://… 或 http://127.0.0.1:8545"),
            );
        });
        let clicked = ui.button("添加").clicked();
        if let Some(message) = &self.custom_error {
            ui.label(RichText::new(message).color(RED));
        }
        if clicked {
            let network = Network {
                name: self.new_name.trim().to_string(),
                rpc_url: self.new_url.trim().to_string(),
            };
            match self.add_network(network) {
                Ok(()) => {
                    self.new_name.clear();
                    self.new_url.clear();
                    self.custom_error = None;
                }
                Err(message) => self.custom_error = Some(message),
            }
        }
    }

    /// 显示某个请求的状态：进行中 / 还没查 / 出错 / 正常结果
    fn show_cell(&self, ui: &mut egui::Ui, kind: Kind, render: impl FnOnce(&mut egui::Ui, &Value)) {
        if self.inflight.contains(&kind) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("请求中…");
            });
        } else {
            match self.results.get(&kind) {
                None => ui.label(RichText::new("尚未查询").color(GRAY)),
                Some(Err(message)) => ui.label(RichText::new(message).color(RED)),
                Some(Ok(Value::Null)) => {
                    ui.label(RichText::new("节点返回 null：没有找到对应数据").color(GRAY));
                }
                Some(Ok(value)) => render(ui, value),
            }
        }
    }
}

// ---------- 输入校验 ----------

/// 检查是否是 `0x` + 指定位数的十六进制，通过则返回小写形式
fn validate_hex(input: &str, digits: usize, what: &str) -> Result<String, String> {
    let text = input.trim();
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(body) if body.len() == digits && body.chars().all(|c| c.is_ascii_hexdigit()) => {
            Ok(format!("0x{}", body.to_ascii_lowercase()))
        }
        _ => Err(format!(
            "{what}格式不对：应为 0x 加 {digits} 位十六进制字符，共 {} 位；现在输入的是 {} 位",
            digits + 2,
            text.chars().count()
        )),
    }
}

fn validate_address(input: &str) -> Result<String, String> {
    validate_hex(input, 40, "地址")
}

/// 把用户输入的区块高度转成 RPC 要的参数：标签（latest）或十六进制数量
fn block_tag(input: &str) -> Result<String, String> {
    let text = input.trim();
    if text.is_empty() || text.eq_ignore_ascii_case("latest") {
        return Ok("latest".to_string());
    }
    if let Some(body) = text.strip_prefix("0x") {
        return units::hex_to_u128(&format!("0x{body}"))
            .map(|_| format!("0x{}", body.to_ascii_lowercase()));
    }
    let number: u128 = text
        .parse()
        .map_err(|_| format!("区块高度应是十进制整数，或留空表示最新：{text}"))?;
    Ok(units::u128_to_hex(number))
}

// ---------- 把 JSON 变成好读的字段 ----------

/// 解析 JSON-RPC 的数量字段（`"0x..."`）
fn hex_quantity(value: &Value) -> Option<u128> {
    units::hex_to_u128(value.as_str()?).ok()
}

/// Wei 金额 → "x ETH"
fn amount(value: &Value) -> String {
    match hex_quantity(value) {
        Some(wei) => format!("{} ETH", units::wei_to_ether(wei)),
        None => value.to_string(),
    }
}

/// Wei 单价 → "x Gwei"
fn gwei(value: &Value) -> String {
    match hex_quantity(value) {
        Some(wei) => format!("{} Gwei", units::wei_to_gwei(wei)),
        None => value.to_string(),
    }
}

/// 十六进制数量 → 十进制文本
fn decimal(value: &Value) -> String {
    match hex_quantity(value) {
        Some(n) => n.to_string(),
        None => value.to_string(),
    }
}

fn tx_fields(tx: &Value) -> Vec<(&'static str, String)> {
    let to = match tx["to"].as_str() {
        Some(to) => to.to_string(),
        None => "（无：这是一笔创建合约的交易）".to_string(),
    };
    vec![
        ("发送方", tx["from"].as_str().unwrap_or("?").to_string()),
        ("接收方", to),
        ("金额", amount(&tx["value"])),
        ("所在区块", match tx["blockNumber"].as_str() {
            Some(_) => decimal(&tx["blockNumber"]),
            None => "还没被打包进区块".to_string(),
        }),
        ("Gas 上限", decimal(&tx["gas"])),
        ("Gas 单价", gwei(&tx["gasPrice"])),
        ("序号", decimal(&tx["nonce"])),
    ]
}

fn receipt_fields(receipt: &Value) -> Vec<(&'static str, String)> {
    let status = match hex_quantity(&receipt["status"]) {
        Some(1) => "成功".to_string(),
        Some(0) => "失败（执行出错，Gas 照扣）".to_string(),
        _ => "未知".to_string(),
    };
    let price = match receipt.get("effectiveGasPrice") {
        Some(_) => gwei(&receipt["effectiveGasPrice"]),
        None => gwei(&receipt["gasUsed"]),
    };
    vec![
        ("执行结果", status),
        ("所在区块", decimal(&receipt["blockNumber"])),
        ("Gas 用量", decimal(&receipt["gasUsed"])),
        ("实际单价", price),
        (
            "产生的事件日志",
            receipt["logs"].as_array().map(Vec::len).unwrap_or(0).to_string(),
        ),
    ]
}

fn block_fields(block: &Value) -> Vec<(&'static str, String)> {
    let tx_count = block["transactions"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    vec![
        ("高度", decimal(&block["number"])),
        ("哈希", block["hash"].as_str().unwrap_or("?").to_string()),
        ("时间戳", decimal(&block["timestamp"])),
        ("交易数", tx_count.to_string()),
        ("父区块哈希", block["parentHash"].as_str().unwrap_or("?").to_string()),
        ("Gas 上限", decimal(&block["gasLimit"])),
        ("Gas 用量", decimal(&block["gasUsed"])),
    ]
}

// ---------- 小的界面部件 ----------

/// 一行输入框 + 按钮。按回车和点按钮效果相同。返回 (输入框响应, 是否提交)
fn input_row(ui: &mut egui::Ui, text: &mut String, hint: &str, button: &str, enabled: bool) -> (egui::Response, bool) {
    ui.horizontal(|ui| {
        let response = ui.add(
            egui::TextEdit::singleline(text)
                .desired_width(f32::INFINITY)
                .hint_text(hint),
        );
        let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let clicked = ui.add_enabled(enabled, egui::Button::new(button)).clicked();
        (response, clicked || (enter && enabled))
    })
    .inner
}

/// 只读的等宽文本块，用来显示 JSON 和哈希
fn code_block(ui: &mut egui::Ui, text: &str) {
    let mut text = truncate(text, MAX_LOG_CHARS).to_string();
    ui.add(
        egui::TextEdit::multiline(&mut text)
            .code_editor()
            .desired_width(f32::INFINITY)
            .interactive(false),
    );
}

/// “名称: 值”表格
fn fields(ui: &mut egui::Ui, rows: Vec<(&'static str, String)>) {
    egui::Grid::new("fields")
        .num_columns(2)
        .spacing([20.0, 6.0])
        .show(ui, |ui| {
            for (name, value) in rows {
                ui.label(RichText::new(name).color(GRAY));
                ui.label(RichText::new(value).monospace());
                ui.end_row();
            }
        });
}

/// 折叠起来的原始 JSON
fn raw_json(ui: &mut egui::Ui, id: &'static str, value: &Value) {
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    egui::CollapsingHeader::new("原始 JSON")
        .id_salt(id)
        .show(ui, |ui| code_block(ui, &text));
}

fn unparsable(value: &Value) -> RichText {
    RichText::new(format!("无法解析：{value}")).color(RED)
}

/// 换算工具的输出：没输入时不显示，格式不对时提示
fn outcome(result: Result<String, String>) -> RichText {
    let text = result.unwrap_or_else(|message| {
        // 输入为空不算错，只是还没填
        if message.contains("缺 0x") || message.ends_with("：") || message.contains("：") {
            String::new()
        } else {
            message
        }
    });
    if text.is_empty() {
        RichText::new("")
    } else if result.is_err() {
        RichText::new(text).color(RED)
    } else {
        RichText::new(text).monospace().strong()
    }
}

/// 过长的文本只保留开头部分
fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max).collect();
    format!("{head}\n…（内容过长已截断）")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(input: &str, digits: usize) -> Result<String, String> {
        validate_hex(input, digits, "数据")
    }

    #[test]
    fn 校验十六进制输入() {
        assert_eq!(hex("0xAb", 2).unwrap(), "0xab");
        assert_eq!(hex("  0xAb ", 2).unwrap(), "0xab");
        assert!(hex("0xabc", 2).is_err()); // 位数不对
        assert!(hex("0xzz", 2).is_err()); // 不是十六进制字符
        assert!(hex("abc", 2).is_err()); // 缺 0x 前缀
        assert!(hex("", 2).is_err());
    }

    #[test]
    fn 区块高度转参数() {
        assert_eq!(block_tag("").unwrap(), "latest");
        assert_eq!(block_tag(" latest ").unwrap(), "latest");
        assert_eq!(block_tag("123").unwrap(), "0x7b");
        assert_eq!(block_tag("0x7B").unwrap(), "0x7b");
        assert!(block_tag("abc").is_err());
    }

    #[test]
    fn 交易字段() {
        let tx = json!({
            "from": "0x1111111111111111111111111111111111111111",
            "to": "0x2222222222222222222222222222222222222222",
            "value": "0xde0b6b3a7640000",
            "blockNumber": null,
            "gas": "0x5208",
            "gasPrice": "0x3b9aca00",
            "nonce": "0x7",
        });
        let fields = tx_fields(&tx);
        let map: HashMap<_, _> = fields.iter().map(|(k, v)| (*k, v.as_str())).collect();
        assert_eq!(map["金额"], "1 ETH");
        assert_eq!(map["所在区块"], "还没被打包进区块");
        assert_eq!(map["Gas 上限"], "21000");
        assert_eq!(map["Gas 单价"], "1 Gwei");
        assert_eq!(map["序号"], "7");
    }

    #[test]
    fn 没有接收方的是合约创建交易() {
        let fields = tx_fields(&json!({"to": null}));
        assert!(fields[1].1.contains("创建合约"));
    }
}
