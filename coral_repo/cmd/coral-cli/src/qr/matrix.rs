//! QR Code matrix placement: finder, timing, alignment, data zig-zag, mask 0, and BCH format info.

use super::rs::VersionSpec;

pub(super) fn build_matrix(spec: &VersionSpec, codewords: &[u8]) -> Vec<Vec<bool>> {
    let n = spec.size;
    let mut grid = vec![vec![false; n]; n];
    let mut func = vec![vec![false; n]; n];

    draw_finder(&mut grid, &mut func, 0, 0);
    draw_finder(&mut grid, &mut func, 0, n - 7);
    draw_finder(&mut grid, &mut func, n - 7, 0);

    for i in 8..(n - 8) {
        set_func(&mut grid, &mut func, 6, i, i % 2 == 0);
        set_func(&mut grid, &mut func, i, 6, i % 2 == 0);
    }
    if let Some(pos) = spec.align {
        draw_alignment(&mut grid, &mut func, pos, pos);
    }
    set_func(&mut grid, &mut func, n - 8, 8, true); // Dark module
    reserve_format(&mut func, n);

    place_data_and_mask(&mut grid, &func, codewords);
    write_format_bits(&mut grid, n, compute_format_bits(0b01, 0));
    grid
}

fn set_func(grid: &mut [Vec<bool>], func: &mut [Vec<bool>], r: usize, c: usize, dark: bool) {
    grid[r][c] = dark;
    func[r][c] = true;
}

fn draw_finder(grid: &mut [Vec<bool>], func: &mut [Vec<bool>], top: usize, left: usize) {
    let n = grid.len() as isize;
    for dr in -1..=7 {
        for dc in -1..=7 {
            let r = top as isize + dr;
            let c = left as isize + dc;
            if r < 0 || c < 0 || r >= n || c >= n {
                continue;
            }
            let dark = (0..=6).contains(&dr)
                && (0..=6).contains(&dc)
                && (dr == 0
                    || dr == 6
                    || dc == 0
                    || dc == 6
                    || ((2..=4).contains(&dr) && (2..=4).contains(&dc)));
            set_func(grid, func, r as usize, c as usize, dark);
        }
    }
}

fn draw_alignment(grid: &mut [Vec<bool>], func: &mut [Vec<bool>], cr: usize, cc: usize) {
    for dr in -2isize..=2 {
        for dc in -2isize..=2 {
            let dark = dr.abs().max(dc.abs()) != 1;
            set_func(grid, func, (cr as isize + dr) as usize, (cc as isize + dc) as usize, dark);
        }
    }
}

fn reserve_format(func: &mut [Vec<bool>], n: usize) {
    for i in 0..=8 {
        func[8][i] = true;
        func[i][8] = true;
    }
    for i in 0..8 {
        func[8][n - 1 - i] = true;
        func[n - 1 - i][8] = true;
    }
}

fn place_data_and_mask(grid: &mut [Vec<bool>], func: &[Vec<bool>], codewords: &[u8]) {
    let n = grid.len();
    let mut bit_idx = 0usize;
    let total_bits = codewords.len() * 8;
    let mut up = true;
    let mut col = n as isize - 1;
    while col >= 1 {
        if col == 6 {
            col -= 1;
        }
        for step in 0..n {
            let r = if up { n - 1 - step } else { step };
            for dx in 0..2 {
                let c = (col - dx) as usize;
                if func[r][c] {
                    continue;
                }
                let raw = if bit_idx < total_bits {
                    ((codewords[bit_idx / 8] >> (7 - (bit_idx % 8))) & 1) != 0
                } else {
                    false
                };
                bit_idx += 1;
                grid[r][c] = raw ^ ((r + c).is_multiple_of(2));
            }
        }
        up = !up;
        col -= 2;
    }
}

pub(super) fn compute_format_bits(ecc_bits: u16, mask: u16) -> u16 {
    let data = (ecc_bits << 3) | (mask & 0b111);
    let mut rem = data << 10;
    for i in (0..5).rev() {
        if ((rem >> (i + 10)) & 1) != 0 {
            rem ^= 0x537 << i;
        }
    }
    ((data << 10) | rem) ^ 0x5412
}

fn write_format_bits(grid: &mut [Vec<bool>], n: usize, bits: u16) {
    let bit = |i: usize| ((bits >> i) & 1) != 0;
    for i in 0..=5 {
        grid[8][i] = bit(14 - i);
        grid[n - 1 - i][8] = bit(14 - i);
    }
    grid[8][7] = bit(8);
    grid[8][8] = bit(7);
    grid[7][8] = bit(6);
    for i in 0..6 {
        grid[5 - i][8] = bit(5 - i);
    }
    grid[n - 7][8] = bit(8);
    for i in 0..8 {
        grid[8][n - 8 + i] = bit(7 - i);
    }
}
