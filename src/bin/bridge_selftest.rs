//! 解析对拍用：读 stdin 每一行，输出 "<hex>\t<ts:.3>"，不匹配的行输出 "-"
#[path = "../bridge.rs"]
mod bridge;

use std::io::BufRead;

fn main() {
    for line in std::io::stdin().lock().lines() {
        let Ok(raw) = line else { break };
        match bridge::parse_line(&raw) {
            Some((hex, ts)) => println!("{hex}\t{ts:.3}"),
            None => println!("-"),
        }
    }
}
