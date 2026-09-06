//! 请求签名与敏感参数构造。
//!
//! - `timestamp` 参数 = AES-128/ECB/PKCS7(毫秒时间戳字符串) 的 hex
//! - `downloadId` = AES("{fileId}|{userId}") 的 hex
//! - `auth`       = AES("{fileId}|{ts}") 的 hex
//!
//! 密钥与算法来自官网前端 JS 的公开常量（行为与 OpenList drivers/ilanzou 观察一致），
//! 本模块为独立实现。

use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
use aes::Aes128;

/// 优享版 app 签名密钥（16 字节）。
pub const APP_SECRET: &[u8; 16] = b"lanZouY-disk-app";

/// AES-128/ECB + PKCS7 加密。
pub fn aes128_ecb_pkcs7_encrypt(key: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
    let cipher = Aes128::new_from_slice(key).expect("key 长度由类型保证");
    let pad = 16 - (plaintext.len() % 16);
    let mut buf = Vec::with_capacity(plaintext.len() + pad);
    buf.extend_from_slice(plaintext);
    buf.resize(plaintext.len() + pad, pad as u8);
    for chunk in buf.as_chunks_mut::<16>().0 {
        cipher.encrypt_block(GenericArray::from_mut_slice(chunk));
    }
    buf
}

/// `timestamp` 参数值。
pub fn timestamp_hex(now_ms: i64) -> String {
    hex::encode(aes128_ecb_pkcs7_encrypt(APP_SECRET, now_ms.to_string().as_bytes()))
}

/// `downloadId` 参数值。
pub fn download_id_hex(file_id: i64, user_id: &str) -> String {
    let raw = format!("{file_id}|{user_id}");
    hex::encode(aes128_ecb_pkcs7_encrypt(APP_SECRET, raw.as_bytes()))
}

/// `auth` 参数值（与 timestamp 共用同一毫秒值）。
pub fn download_auth_hex(file_id: i64, now_ms: i64) -> String {
    let raw = format!("{file_id}|{now_ms}");
    hex::encode(aes128_ecb_pkcs7_encrypt(APP_SECRET, raw.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FIPS-197 C.1 AES-128 单块标准向量，验证 ECB 原语正确性。
    #[test]
    fn aes128_primitive_fips197() {
        let key: [u8; 16] = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f,
        ];
        let pt: [u8; 16] = [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ];
        let mut block = GenericArray::clone_from_slice(&pt);
        Aes128::new_from_slice(&key)
            .unwrap()
            .encrypt_block(&mut block);
        assert_eq!(hex::encode(block), "69c4e0d86a7b0430d8cdb78070b4c55a");
    }

    #[test]
    fn pkcs7_padding_lengths() {
        for len in [0usize, 1, 15, 16, 17, 33] {
            let data = vec![b'A'; len];
            let ct = aes128_ecb_pkcs7_encrypt(APP_SECRET, &data);
            assert_eq!(ct.len() % 16, 0);
            assert_eq!(ct.len(), (len / 16 + 1) * 16);
        }
    }

    #[test]
    fn timestamp_shape() {
        let ts = timestamp_hex(1_700_000_000_000);
        // "1700000000000" 13 字节 → 补齐 16 字节 → 32 个 hex 字符
        assert_eq!(ts.len(), 32);
    }

    #[test]
    fn download_params_deterministic() {
        let a = download_id_hex(123, "u1");
        let b = download_id_hex(123, "u1");
        assert_eq!(a, b);
        assert_ne!(a, download_id_hex(124, "u1"));
    }
}
