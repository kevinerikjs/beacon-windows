//! Prints a digest of AES-256-GCM output for many message sizes with fixed key and data,
//! to compare platforms (BEAM-151: Windows ARM64 vs macOS).
use beacon_host_core::phoros_wire::secure::FrameCipher;
fn main() {
    let mut cipher = FrameCipher::new(&[7u8; 32]);
    let mut digest: u64 = 0xcbf29ce484222325;
    for size in (0..9000).step_by(37) {
        let msg: Vec<u8> = (0..size).map(|i| (i * 31 % 251) as u8).collect();
        let sealed = cipher.seal(&msg);
        let mut d: u64 = 0xcbf29ce484222325;
        for b in &sealed { d = (d ^ *b as u64).wrapping_mul(0x100000001b3); }
        if size % 1036 == 0 || size == 3848 { println!("size {size}: {d:016x}"); }
        digest = (digest ^ d).wrapping_mul(0x100000001b3);
    }
    println!("all: {digest:016x}");
}
