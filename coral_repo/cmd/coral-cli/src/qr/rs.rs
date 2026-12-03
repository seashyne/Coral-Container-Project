//! ISO/IEC 18004 QR Version 1–6 ECC-L codeword packing and GF(256) Reed-Solomon math.

use anyhow::Result;

pub(super) struct VersionSpec {
    pub size: usize,
    pub total_data: usize,
    pub blocks: usize,
    pub ec_per_block: usize,
    pub align: Option<usize>,
}

const VERSIONS: &[VersionSpec] = &[
    VersionSpec { size: 21, total_data: 19, blocks: 1, ec_per_block: 7, align: None },
    VersionSpec { size: 25, total_data: 34, blocks: 1, ec_per_block: 10, align: Some(18) },
    VersionSpec { size: 29, total_data: 55, blocks: 1, ec_per_block: 15, align: Some(22) },
    VersionSpec { size: 33, total_data: 80, blocks: 1, ec_per_block: 20, align: Some(26) },
    VersionSpec { size: 37, total_data: 108, blocks: 1, ec_per_block: 26, align: Some(30) },
    VersionSpec { size: 41, total_data: 136, blocks: 2, ec_per_block: 18, align: Some(34) },
];

pub(super) fn select_version(data_len: usize) -> Result<&'static VersionSpec> {
    VERSIONS
        .iter()
        .find(|v| data_len + 2 <= v.total_data)
        .ok_or_else(|| anyhow::anyhow!("QR payload too long ({data_len} bytes, max 134)"))
}

pub(super) fn build_codewords(data: &[u8], spec: &VersionSpec) -> Vec<u8> {
    let mut bits = Vec::with_capacity(spec.total_data * 8);
    push_bits(&mut bits, 0b0100, 4); // Byte mode
    push_bits(&mut bits, data.len() as u32, 8);
    for &b in data {
        push_bits(&mut bits, b as u32, 8);
    }
    let max_bits = spec.total_data * 8;
    let term = (max_bits - bits.len()).min(4);
    push_bits(&mut bits, 0, term);
    while !bits.len().is_multiple_of(8) {
        bits.push(false);
    }

    let mut bytes = Vec::with_capacity(spec.total_data);
    for chunk in bits.chunks(8) {
        let mut val = 0u8;
        for &b in chunk {
            val = (val << 1) | u8::from(b);
        }
        bytes.push(val);
    }
    let pads = [0xECu8, 0x11u8];
    let mut pi = 0;
    while bytes.len() < spec.total_data {
        bytes.push(pads[pi % 2]);
        pi += 1;
    }

    let data_per_block = spec.total_data / spec.blocks;
    let gen_poly = rs_generator(spec.ec_per_block);
    let mut data_blocks = Vec::with_capacity(spec.blocks);
    let mut ec_blocks = Vec::with_capacity(spec.blocks);
    for b in 0..spec.blocks {
        let slice = &bytes[b * data_per_block..(b + 1) * data_per_block];
        data_blocks.push(slice.to_vec());
        ec_blocks.push(rs_remainder(slice, &gen_poly));
    }

    let mut out = Vec::with_capacity(spec.total_data + spec.blocks * spec.ec_per_block);
    for i in 0..data_per_block {
        for blk in &data_blocks {
            out.push(blk[i]);
        }
    }
    for i in 0..spec.ec_per_block {
        for blk in &ec_blocks {
            out.push(blk[i]);
        }
    }
    out
}

fn push_bits(bits: &mut Vec<bool>, val: u32, len: usize) {
    for i in (0..len).rev() {
        bits.push(((val >> i) & 1) != 0);
    }
}

fn gf_mul(mut x: u8, mut y: u8) -> u8 {
    let mut z = 0u8;
    for _ in 0..8 {
        if (y & 1) != 0 {
            z ^= x;
        }
        let hi = (x & 0x80) != 0;
        x <<= 1;
        if hi {
            x ^= 0x1D;
        }
        y >>= 1;
    }
    z
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![0u8; degree];
    poly[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            poly[j] = gf_mul(poly[j], root);
            if j + 1 < degree {
                poly[j] ^= poly[j + 1];
            }
        }
        root = gf_mul(root, 0x02);
    }
    poly
}

fn rs_remainder(data: &[u8], gen_poly: &[u8]) -> Vec<u8> {
    let mut rem = vec![0u8; gen_poly.len()];
    for &b in data {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        *rem.last_mut().unwrap() = 0;
        for (r, &g) in rem.iter_mut().zip(gen_poly.iter()) {
            *r ^= gf_mul(g, factor);
        }
    }
    rem
}
