//! Pure-Rust ISO/IEC 18004 QR Code encoder (`qr::rs` Reed-Solomon + `qr::matrix` layout)
//! and Unicode half-block terminal renderer for `coral web qr`.

mod matrix;
mod rs;

use anyhow::Result;
use std::net::UdpSocket;

/// Encodes `payload` as a QR matrix (`true` = dark module) and renders it as compact
/// Unicode half-blocks (`▀`, `▄`, `█`, ` `) with a 2-module quiet zone for mobile cameras.
pub fn render_terminal_qr(payload: &str) -> Result<String> {
    let grid = encode_qr_matrix(payload.as_bytes())?;
    let n = grid.len();
    let quiet = 2usize;
    let total = n + quiet * 2;
    let at = |r: usize, c: usize| -> bool {
        if r < quiet || c < quiet || r >= quiet + n || c >= quiet + n {
            false
        } else {
            grid[r - quiet][c - quiet]
        }
    };

    let mut out = String::new();
    let mut r = 0;
    while r < total {
        for c in 0..total {
            let top_dark = at(r, c);
            let bot_dark = if r + 1 < total { at(r + 1, c) } else { false };
            let ch = match (top_dark, bot_dark) {
                (false, false) => '█',
                (false, true) => '▀',
                (true, false) => '▄',
                (true, true) => ' ',
            };
            out.push(ch);
        }
        out.push('\n');
        r += 2;
    }
    Ok(out)
}

/// Detects the primary non-loopback LAN IPv4 address without sending network traffic.
pub fn detect_lan_ip() -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
        && sock.connect("192.0.2.1:80").is_ok()
        && let Ok(local) = sock.local_addr()
        && !local.ip().is_loopback()
    {
        return local.ip().to_string();
    }
    "127.0.0.1".into()
}

pub fn encode_qr_matrix(data: &[u8]) -> Result<Vec<Vec<bool>>> {
    let spec = rs::select_version(data.len())?;
    let codewords = rs::build_codewords(data, spec);
    Ok(matrix::build_matrix(spec, &codewords))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_pairing_url_and_computes_iso_format_bits() {
        assert_eq!(matrix::compute_format_bits(0b01, 0), 0x77C4);
        let url = "http://192.168.1.42:9090/#token=coral-secret-token";
        let m = encode_qr_matrix(url.as_bytes()).unwrap();
        assert_eq!(m.len(), 29);
        assert!(m[0][0] && m[0][6] && m[6][0] && m[6][6] && m[3][3]);
        let art = render_terminal_qr(url).unwrap();
        assert!(art.lines().count() >= 15);
    }
}
