//! 数值与单位换算。
//!
//! JSON-RPC 返回的“数量”都是十六进制字符串（如 `"0x1a2b"`），
//! 余额、Gas 价这类金额的最小单位是 Wei（1 Ether = 10^18 Wei）。

/// 1 Ether 等于多少 Wei
pub const WEI_PER_ETHER: u128 = 1_000_000_000_000_000_000;

/// 把 JSON-RPC 的数量字段（`"0x..."`）解析成整数
pub fn hex_to_u128(s: &str) -> Result<u128, String> {
    let digits = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .ok_or_else(|| format!("不是十六进制（缺 0x 前缀）：{s}"))?;
    if digits.is_empty() {
        return Err("0x 后面没有数字".to_string());
    }
    u128::from_str_radix(digits, 16).map_err(|_| format!("无法解析为十六进制数：{s}"))
}

/// 把整数格式化成 JSON-RPC 使用的十六进制字符串（小写、不带前导零）
pub fn u128_to_hex(n: u128) -> String {
    format!("0x{n:x}")
}

/// Wei 转成 Ether 的十进制字符串，自动去掉末尾多余的 0
///
/// ```
/// assert_eq!(crate::units::wei_to_ether(1_500_000_000_000_000_000), "1.5");
/// ```
pub fn wei_to_ether(wei: u128) -> String {
    format_units(wei, 18)
}

/// Wei 转成 Gwei（Gas 价常用单位，1 Gwei = 10^9 Wei）
pub fn wei_to_gwei(wei: u128) -> String {
    format_units(wei, 9)
}

/// 把最小单位的整数按 `decimals` 位小数格式化
fn format_units(amount: u128, decimals: u32) -> String {
    let unit = 10u128
        .checked_pow(decimals)
        .expect("小数位过大"); // 18、9 都远在范围内
    let (whole, frac) = (amount / unit, amount % unit);
    if frac == 0 {
        return whole.to_string();
    }
    let frac = format!("{frac:0width$}", width = decimals as usize);
    let frac = frac.trim_end_matches('0');
    format!("{whole}.{frac}")
}

/// 把十进制的 Ether 字符串（如 `"1.5"`）转回 Wei
pub fn ether_to_wei(text: &str) -> Result<u128, String> {
    parse_units(text.trim(), 18).map_err(|_| format!("无法解析为 Ether 金额：{text}"))
}

fn parse_units(text: &str, decimals: u32) -> Result<u128, ()> {
    let (whole, frac) = match text.split_once('.') {
        Some((w, f)) => (w, f),
        None => (text, ""),
    };
    let whole = if whole.is_empty() { "0" } else { whole };
    if frac.len() > decimals as usize {
        return Err(());
    }
    let whole: u128 = whole.parse().map_err(|_| ())?;
    let frac = format!("{frac:0width$}", width = decimals as usize);
    let frac: u128 = frac.parse().map_err(|_| ())?;
    let unit = 10u128
        .checked_pow(decimals)
        .ok_or(())?;
    whole.checked_mul(unit).and_then(|w| w.checked_add(frac)).ok_or(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 解析十六进制数量() {
        assert_eq!(hex_to_u128("0x0").unwrap(), 0);
        assert_eq!(hex_to_u128("0x1a2b").unwrap(), 0x1a2b);
        assert_eq!(hex_to_u128("0XAA").unwrap(), 170);
        assert!(hex_to_u128("123").is_err());
        assert!(hex_to_u128("0xzz").is_err());
        assert!(hex_to_u128("0x").is_err());
    }

    #[test]
    fn 整数转十六进制() {
        assert_eq!(u128_to_hex(0), "0x0");
        assert_eq!(u128_to_hex(255), "0xff");
        assert_eq!(u128_to_hex(0x1a2b), "0x1a2b");
    }

    #[test]
    fn wei_转_ether() {
        assert_eq!(wei_to_ether(0), "0");
        assert_eq!(wei_to_ether(WEI_PER_ETHER), "1");
        assert_eq!(wei_to_ether(1_500_000_000_000_000_000), "1.5");
        assert_eq!(wei_to_ether(1), "0.000000000000000001");
        assert_eq!(wei_to_ether(1_234_567_890_000_000_000), "1.23456789");
    }

    #[test]
    fn wei_转_gwei() {
        assert_eq!(wei_to_gwei(0), "0");
        assert_eq!(wei_to_gwei(2_500_000_000), "2.5");
    }

    #[test]
    fn ether_转_wei() {
        assert_eq!(ether_to_wei("0").unwrap(), 0);
        assert_eq!(ether_to_wei("1").unwrap(), WEI_PER_ETHER);
        assert_eq!(ether_to_wei("1.5").unwrap(), 1_500_000_000_000_000_000);
        assert_eq!(ether_to_wei(".5").unwrap(), WEI_PER_ETHER / 2);
        assert_eq!(ether_to_wei(" 2 ").unwrap(), 2 * WEI_PER_ETHER);
    }

    #[test]
    fn ether_转_wei_的非法输入() {
        assert!(ether_to_wei("abc").is_err());
        assert!(ether_to_wei("1.2.3").is_err());
        assert!(ether_to_wei("1.0000000000000000001").is_err()); // 超过 18 位小数
        assert!(ether_to_wei("-1").is_err());
        assert!(ether_to_wei("").is_ok()); // 空串按 0 处理
    }
}
