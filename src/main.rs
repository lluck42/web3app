#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")] // 发布版不显示控制台黑窗口

mod app;
mod chain;
mod rpc;
mod units;

use std::sync::Arc;

use app::App;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([860.0, 520.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Web3 学习客户端",
        options,
        Box::new(|cc| {
            setup_fonts(&cc.egui_ctx);
            setup_style(&cc.egui_ctx);
            Ok(Box::new(App::new()))
        }),
    )
}

/// egui 自带的字体不含中文，这里加载 Windows 系统自带的微软雅黑
fn setup_fonts(ctx: &egui::Context) {
    let candidates = [
        "C:/Windows/Fonts/msyh.ttc",
        "C:/Windows/Fonts/simhei.ttf",
        "C:/Windows/Fonts/simsun.ttc",
    ];
    let Some(bytes) = candidates.iter().find_map(|p| std::fs::read(p).ok()) else {
        return; // 找不到系统字体就继续用默认字体
    };

    let mut fonts = egui::FontDefinitions::default();
    fonts
        .font_data
        .insert("system_cjk".into(), Arc::new(egui::FontData::from_owned(bytes)));
    // 把中文字体排在默认字体后面：英文数字仍用默认字体，遇到中文再回退到雅黑
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        if let Some(list) = fonts.families.get_mut(&family) {
            list.push("system_cjk".into());
        }
    }
    ctx.set_fonts(fonts);
}

/// 默认字号偏小，整体调大一些
fn setup_style(ctx: &egui::Context) {
    use egui::{FontFamily, FontId, TextStyle};
    ctx.style_mut(|style| {
        for (kind, size) in [
            (TextStyle::Small, 12.0),
            (TextStyle::Body, 15.0),
            (TextStyle::Button, 15.0),
            (TextStyle::Heading, 20.0),
            (TextStyle::Monospace, 14.0),
        ] {
            let family = if kind == TextStyle::Monospace {
                FontFamily::Monospace
            } else {
                FontFamily::Proportional
            };
            style.text_styles.insert(kind, FontId::new(size, family));
        }
    });
}
