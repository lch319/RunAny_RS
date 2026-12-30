//! 扩展 JS 运行时用到的「本机能力」实现：哈希 / 压缩包 / 剪贴板图像 / 语音 / 程序查找。
//!
//! 与 `ext_js.rs` 的宿主调用分开：这里都是纯函数（或只碰标准库 + 已启用的 win32 封装），
//! 不依赖 QuickJS，方便单测。

use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

// ---------------------------------------------------------------------------
// 哈希（md5 / sha1 手写，sha256 / sha512 / hmac 走 RustCrypto）
// ---------------------------------------------------------------------------

fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6,
        10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());
    let (mut a0, mut b0, mut c0, mut d0) =
        (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (index, word) in m.iter_mut().enumerate() {
            *word = u32::from_le_bytes([
                chunk[index * 4],
                chunk[index * 4 + 1],
                chunk[index * 4 + 2],
                chunk[index * 4 + 3],
            ]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f
                .wrapping_add(a)
                .wrapping_add(K[i])
                .wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for index in 0..16 {
            w[index] = u32::from_be_bytes([
                chunk[index * 4],
                chunk[index * 4 + 1],
                chunk[index * 4 + 2],
                chunk[index * 4 + 3],
            ]);
        }
        for index in 16..80 {
            w[index] = (w[index - 3] ^ w[index - 8] ^ w[index - 14] ^ w[index - 16])
                .rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (index, word) in w.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (index, word) in h.iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn sha256(data: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).into()
}

fn sha512(data: &[u8]) -> [u8; 64] {
    use sha2::{Digest, Sha512};
    Sha512::digest(data).into()
}

/// `runany.crypto.hash(algo, text)`：支持 md5 / sha1 / sha256 / sha512。
pub fn hash_hex(algo: &str, data: &[u8]) -> Result<String, String> {
    match algo.trim().to_ascii_lowercase().replace(['-', '_'], "").as_str() {
        "md5" => Ok(hex::encode(md5(data))),
        "sha1" => Ok(hex::encode(sha1(data))),
        "sha256" => Ok(hex::encode(sha256(data))),
        "sha512" => Ok(hex::encode(sha512(data))),
        other => Err(format!("不支持的哈希算法「{other}」（可用：md5 / sha1 / sha256 / sha512）")),
    }
}

/// `runany.crypto.hmac(algo, key, text)`：支持 sha256 / sha512（也接受 sha1 / md5 的写法，但只实现了这两种）。
pub fn hmac_hex(algo: &str, key: &[u8], data: &[u8]) -> Result<String, String> {
    use hmac::{Hmac, Mac};
    match algo.trim().to_ascii_lowercase().replace(['-', '_'], "").as_str() {
        "sha256" | "hmacsha256" => {
            let mut mac = Hmac::<sha2::Sha256>::new_from_slice(key).map_err(|err| err.to_string())?;
            mac.update(data);
            Ok(hex::encode(mac.finalize().into_bytes()))
        }
        "sha512" | "hmacsha512" => {
            let mut mac = Hmac::<sha2::Sha512>::new_from_slice(key).map_err(|err| err.to_string())?;
            mac.update(data);
            Ok(hex::encode(mac.finalize().into_bytes()))
        }
        other => Err(format!("不支持的 HMAC 算法「{other}」（可用：sha256 / sha512）")),
    }
}

/// UUID v4（随机）。
pub fn uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::getrandom(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = hex::encode(bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// 随机字节：`format = "hex" | "base64"`。
pub fn random_bytes(len: usize, format: &str) -> Result<String, String> {
    let len = len.clamp(1, 1024);
    let mut bytes = vec![0u8; len];
    getrandom::getrandom(&mut bytes).map_err(|err| err.to_string())?;
    match format.trim().to_ascii_lowercase().as_str() {
        "" | "hex" => Ok(hex::encode(bytes)),
        "base64" | "b64" => Ok(base64_encode(&bytes)),
        other => Err(format!("不支持的格式「{other}」（可用：hex / base64）")),
    }
}

pub fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

pub fn base64_decode(text: &str) -> Result<Vec<u8>, String> {
    use base64::Engine;
    let cleaned: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(cleaned)
        .map_err(|err| format!("base64 解码失败：{err}"))
}

// ---------------------------------------------------------------------------
// 程序查找 / 临时 HTML 页面
// ---------------------------------------------------------------------------

/// 在 PATH 里找一个可执行文件（`runany.which`），找不到返回 `None`。
pub fn which(name: &str) -> Option<String> {
    let name = name.trim().trim_matches('"');
    if name.is_empty() {
        return None;
    }
    let candidate = Path::new(name);
    if candidate.is_absolute() {
        return candidate.is_file().then(|| candidate.display().to_string());
    }
    let exts: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
        .split(';')
        .filter(|part| !part.is_empty())
        .map(|part| part.to_ascii_lowercase())
        .collect();
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let direct = dir.join(name);
        if direct.is_file() {
            return Some(direct.display().to_string());
        }
        if candidate.extension().is_none() {
            for ext in &exts {
                let with_ext = dir.join(format!("{name}{ext}"));
                if with_ext.is_file() {
                    return Some(with_ext.display().to_string());
                }
            }
        }
    }
    None
}

/// 把一段 HTML 写到临时文件并用默认浏览器打开（`runany.openHtml`）。
pub fn open_html(html: &str) -> Result<String, String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(1);
    if html.len() > 2 * 1024 * 1024 {
        return Err("HTML 内容超过 2 MB".into());
    }
    let seq = SEQ.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!(
        "runany-ext-page-{}-{seq}.html",
        std::process::id()
    ));
    std::fs::write(&path, html.as_bytes()).map_err(|err| format!("写入临时页面失败：{err}"))?;
    let text = path.display().to_string();
    crate::win32::open_url(&text);
    Ok(text)
}

// ---------------------------------------------------------------------------
// 剪贴板图像（PNG / DIB 互转）
// ---------------------------------------------------------------------------

/// 读剪贴板里的图片，统一转成 PNG 字节。
pub fn clipboard_image_png() -> Result<Vec<u8>, String> {
    if let Some(png) = crate::win32::read_clipboard_png() {
        if png.starts_with(&[0x89, b'P', b'N', b'G']) {
            return Ok(png);
        }
    }
    if let Some(dib) = crate::win32::read_clipboard_dib() {
        return dib_to_png(&dib);
    }
    Err("剪贴板里没有图片".into())
}

/// 把 `CF_DIB` / `CF_DIBV5` 的原始字节加上 BMP 文件头，再用 `image` 解码成 PNG。
pub fn dib_to_png(dib: &[u8]) -> Result<Vec<u8>, String> {
    if dib.len() < 40 {
        return Err("剪贴板图像数据损坏".into());
    }
    let header_size = u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]) as usize;
    let bit_count = u16::from_le_bytes([dib[14], dib[15]]) as usize;
    let compression = u32::from_le_bytes([dib[16], dib[17], dib[18], dib[19]]);
    let colors_used = u32::from_le_bytes([dib[32], dib[33], dib[34], dib[35]]) as usize;
    let mut palette = 0usize;
    if bit_count <= 8 && compression == 0 {
        palette = if colors_used > 0 { colors_used } else { 1usize << bit_count } * 4;
    }
    let pixel_offset = 14 + header_size + palette;
    let mut bmp = Vec::with_capacity(14 + dib.len());
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&((14 + dib.len()) as u32).to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&(pixel_offset as u32).to_le_bytes());
    bmp.extend_from_slice(dib);
    let decoded = image::load_from_memory_with_format(&bmp, image::ImageFormat::Bmp)
        .map_err(|err| format!("剪贴板图像解码失败：{err}"))?;
    let mut cursor = std::io::Cursor::new(Vec::new());
    decoded
        .write_to(&mut cursor, image::ImageFormat::Png)
        .map_err(|err| format!("PNG 编码失败：{err}"))?;
    Ok(cursor.into_inner())
}

/// 把本地图片写进剪贴板：同时给 CF_DIB（BITMAPV5HEADER，32 位 BGRA）和 PNG 注册格式。
pub fn clipboard_write_image(path: &Path) -> Result<(u32, u32), String> {
    let bytes = std::fs::read(path).map_err(|err| format!("读取图片失败：{err}"))?;
    if bytes.len() > 32 * 1024 * 1024 {
        return Err("图片超过 32 MB".into());
    }
    write_clipboard_image_bytes(&bytes)
}

/// 同 `clipboard_write_image`，直接给图片字节（支持 PNG / JPEG / BMP / GIF / WebP）。
pub fn write_clipboard_image_bytes(bytes: &[u8]) -> Result<(u32, u32), String> {
    let decoded = image::load_from_memory(bytes).map_err(|err| format!("图片解码失败：{err}"))?;
    let (width, height) = (decoded.width(), decoded.height());
    let rgba = decoded.to_rgba8();
    // BITMAPV5HEADER（124 字节）+ 像素数据（自底向上，BGRA）
    let mut dib: Vec<u8> = Vec::with_capacity(124 + (width as usize) * (height as usize) * 4);
    let push_u32 = |dib: &mut Vec<u8>, value: u32| dib.extend_from_slice(&value.to_le_bytes());
    push_u32(&mut dib, 124); // bV5Size
    dib.extend_from_slice(&(width as i32).to_le_bytes());
    dib.extend_from_slice(&(height as i32).to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes()); // planes
    dib.extend_from_slice(&32u16.to_le_bytes()); // bit count
    push_u32(&mut dib, 3); // BI_BITFIELDS
    push_u32(&mut dib, (width as usize * height as usize * 4) as u32);
    push_u32(&mut dib, 0); // x ppm
    push_u32(&mut dib, 0); // y ppm
    push_u32(&mut dib, 0); // clr used
    push_u32(&mut dib, 0); // clr important
    push_u32(&mut dib, 0x00FF_0000); // red mask
    push_u32(&mut dib, 0x0000_FF00); // green mask
    push_u32(&mut dib, 0x0000_00FF); // blue mask
    push_u32(&mut dib, 0xFF00_0000); // alpha mask
    push_u32(&mut dib, 0x7352_4742); // 'sRGB'
    for _ in 0..9 {
        push_u32(&mut dib, 0); // endpoints / gamma (36 字节)
    }
    push_u32(&mut dib, 4); // bV5Intent
    push_u32(&mut dib, 0); // profile data
    push_u32(&mut dib, 0); // profile size
    push_u32(&mut dib, 0); // reserved
    for y in (0..height).rev() {
        for x in 0..width {
            let pixel = rgba.get_pixel(x, y);
            dib.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
        }
    }
    let png: Option<Vec<u8>> = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some(bytes.to_vec())
    } else {
        let mut cursor = std::io::Cursor::new(Vec::new());
        decoded
            .write_to(&mut cursor, image::ImageFormat::Png)
            .ok()
            .map(|_| cursor.into_inner())
    };
    crate::win32::write_clipboard_image(&dib, png.as_deref())?;
    Ok((width, height))
}

// ---------------------------------------------------------------------------
// ZIP 压缩包（只用标准库 + flate2 + crc32fast，不引新依赖）
// ---------------------------------------------------------------------------

pub struct ZipEntry {
    pub name: String,
    pub method: u16,
    pub comp_size: u32,
    pub size: u32,
    pub local_offset: u32,
    pub is_dir: bool,
}

fn le16(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

fn le32(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

fn zip_entries(data: &[u8]) -> Result<Vec<ZipEntry>, String> {
    if data.len() < 22 {
        return Err("不是有效的 zip 文件".into());
    }
    let eocd_sig: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
    let search_start = data.len().saturating_sub(65557);
    let mut eocd: Option<usize> = None;
    let mut index = data.len() - 22;
    loop {
        if data[index..index + 4] == eocd_sig {
            eocd = Some(index);
            break;
        }
        if index == search_start {
            break;
        }
        index -= 1;
    }
    let eocd = eocd.ok_or_else(|| "不是有效的 zip 文件（找不到目录区）".to_string())?;
    let count = le16(data, eocd + 10) as usize;
    let cd_offset = le32(data, eocd + 16) as usize;
    let mut entries = Vec::with_capacity(count);
    let mut cursor = cd_offset;
    for _ in 0..count {
        if cursor + 46 > data.len() || data[cursor..cursor + 4] != [0x50, 0x4b, 0x01, 0x02] {
            return Err("zip 目录区损坏".into());
        }
        let flags = le16(data, cursor + 8);
        let method = le16(data, cursor + 10);
        let comp_size = le32(data, cursor + 20);
        let size = le32(data, cursor + 24);
        let name_len = le16(data, cursor + 28) as usize;
        let extra_len = le16(data, cursor + 30) as usize;
        let comment_len = le16(data, cursor + 32) as usize;
        let local_offset = le32(data, cursor + 42);
        if cursor + 46 + name_len > data.len() {
            return Err("zip 目录区损坏".into());
        }
        let raw_name = &data[cursor + 46..cursor + 46 + name_len];
        let name = if flags & 0x0800 != 0 {
            String::from_utf8_lossy(raw_name).into_owned()
        } else {
            // 没标 UTF-8 的名字：先按 UTF-8 试，再退回按 GBK 解码（Windows 压缩工具常见）
            match String::from_utf8(raw_name.to_vec()) {
                Ok(text) => text,
                Err(_) => crate::win32::decode_codepage(raw_name, 936).unwrap_or_else(|| {
                    String::from_utf8_lossy(raw_name).into_owned()
                }),
            }
        };
        entries.push(ZipEntry {
            name: name.replace('\\', "/"),
            method,
            comp_size,
            size,
            local_offset,
            is_dir: name.ends_with('/') || name.ends_with('\\'),
        });
        cursor += 46 + name_len + extra_len + comment_len;
    }
    Ok(entries)
}

/// 压缩包里有哪些文件（`runany.archive.list`）。
pub fn zip_list(path: &Path) -> Result<Vec<serde_json::Value>, String> {
    let data = std::fs::read(path).map_err(|err| format!("读取压缩包失败：{err}"))?;
    let entries = zip_entries(&data)?;
    Ok(entries
        .into_iter()
        .map(|entry| {
            serde_json::json!({
                "name": entry.name,
                "size": entry.size,
                "compressedSize": entry.comp_size,
                "isDir": entry.is_dir,
            })
        })
        .collect())
}

fn entry_data<'a>(data: &'a [u8], entry: &ZipEntry) -> Result<Vec<u8>, String> {
    let at = entry.local_offset as usize;
    if at + 30 > data.len() || data[at..at + 4] != [0x50, 0x4b, 0x03, 0x04] {
        return Err(format!("zip 条目「{}」的文件头损坏", entry.name));
    }
    let name_len = le16(data, at + 26) as usize;
    let extra_len = le16(data, at + 28) as usize;
    let start = at + 30 + name_len + extra_len;
    let end = start + entry.comp_size as usize;
    if end > data.len() {
        return Err(format!("zip 条目「{}」数据越界", entry.name));
    }
    let raw = &data[start..end];
    match entry.method {
        0 => Ok(raw.to_vec()),
        8 => {
            let mut out = Vec::new();
            flate2::read::DeflateDecoder::new(raw)
                .read_to_end(&mut out)
                .map_err(|err| format!("解压「{}」失败：{err}", entry.name))?;
            Ok(out)
        }
        other => Err(format!(
            "zip 条目「{}」用了不支持的压缩方式 {other}（只支持 store / deflate）",
            entry.name
        )),
    }
}

/// 把压缩包解到 `dest`（只允许普通相对路径，防目录穿越）。返回解出的文件数。
pub fn zip_extract(path: &Path, dest: &Path) -> Result<usize, String> {
    let data = std::fs::read(path).map_err(|err| format!("读取压缩包失败：{err}"))?;
    let entries = zip_entries(&data)?;
    std::fs::create_dir_all(dest).map_err(|err| format!("创建目录失败：{err}"))?;
    let mut total = 0u64;
    let mut count = 0usize;
    for entry in &entries {
        let safe_rel = safe_relative(&entry.name)
            .ok_or_else(|| format!("压缩包里的路径「{}」不合法（不允许绝对路径 / ..）", entry.name))?;
        let target: PathBuf = dest.join(&safe_rel);
        if entry.is_dir {
            std::fs::create_dir_all(&target).map_err(|err| format!("创建目录失败：{err}"))?;
            continue;
        }
        total += entry.size as u64;
        if total > 128 * 1024 * 1024 {
            return Err("压缩包解出来超过 128 MB，拒绝继续".into());
        }
        let bytes = entry_data(&data, entry)?;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|err| format!("创建目录失败：{err}"))?;
        }
        std::fs::write(&target, &bytes).map_err(|err| format!("写入「{}」失败：{err}", target.display()))?;
        count += 1;
    }
    Ok(count)
}

/// 把相对路径规整成安全路径（全是普通组件，不允许 `..` / 盘符）。
fn safe_relative(name: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in name.replace('\\', "/").split('/') {
        let part = part.trim();
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.contains(':') {
            return None;
        }
        out.push(part);
    }
    if out.as_os_str().is_empty() {
        return None;
    }
    // 再确认一次：只有普通组件
    if out.components().any(|comp| !matches!(comp, Component::Normal(_))) {
        return None;
    }
    Some(out)
}

fn dos_time_date() -> (u16, u16) {
    let now = crate::win32::local_time();
    let year = if now.year < 1980 { 1980 } else { now.year };
    let date = ((year - 1980) << 9) | ((now.month & 0x0f) << 5) | (now.day & 0x1f);
    let time = ((now.hour & 0x1f) << 11) | ((now.minute & 0x3f) << 5) | ((now.second / 2) & 0x1f);
    (time, date)
}

/// 创建 zip：`entries` 是 `(arcname, 源文件路径)`。返回打包的文件数。
pub fn zip_create(dest: &Path, entries: &[(String, String)]) -> Result<usize, String> {
    if entries.is_empty() {
        return Err("没有要打包的文件".into());
    }
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    let (time, date) = dos_time_date();
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    let mut count = 0usize;
    let mut total_size = 0u64;
    for (arcname, source) in entries {
        let source_path = Path::new(source);
        if !source_path.is_file() {
            return Err(format!("文件不存在：{source}"));
        }
        let bytes = std::fs::read(source_path).map_err(|err| format!("读取「{source}」失败：{err}"))?;
        total_size += bytes.len() as u64;
        if total_size > 256 * 1024 * 1024 {
            return Err("打包内容超过 256 MB".into());
        }
        let crc = crc32fast::hash(&bytes);
        // 先试 deflate，压不小就 store
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&bytes).map_err(|err| err.to_string())?;
        let deflated = encoder.finish().map_err(|err| err.to_string())?;
        let (method, payload): (u16, Vec<u8>) = if deflated.len() < bytes.len() {
            (8, deflated)
        } else {
            (0, bytes.clone())
        };
        let safe_name = arcname.replace('\\', "/");
        if safe_relative(&safe_name).is_none() {
            return Err(format!("包内文件名「{arcname}」不合法"));
        }
        let name_bytes = safe_name.as_bytes();
        let offset = out.len() as u32;
        // 本地文件头
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 文件名
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&time.to_le_bytes());
        out.extend_from_slice(&date.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&payload);
        // 中央目录
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0x0800u16.to_le_bytes());
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&time.to_le_bytes());
        central.extend_from_slice(&date.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        central.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra
        central.extend_from_slice(&0u16.to_le_bytes()); // comment
        central.extend_from_slice(&0u16.to_le_bytes()); // disk
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attr
        central.extend_from_slice(&0u32.to_le_bytes()); // external attr
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
        count += 1;
    }
    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);
    // EOCD
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(count as u16).to_le_bytes());
    out.extend_from_slice(&(count as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    std::fs::write(dest, &out).map_err(|err| format!("写入压缩包失败：{err}"))?;
    Ok(count)
}

// ---------------------------------------------------------------------------
// 语音朗读（SAPI，通过 PowerShell 的 System.Speech，不新增 COM 依赖）
// ---------------------------------------------------------------------------

/// 朗读一段文字（异步：后台 PowerShell 进程用系统 TTS 念，不阻塞脚本）。
pub fn speak(text: &str, rate: i32, volume: i32) -> Result<(), String> {
    use std::process::{Command, Stdio};
    if text.trim().is_empty() {
        return Err("speak 需要文字".into());
    }
    if text.chars().count() > 2000 {
        return Err("朗读文字太长（最多 2000 字）".into());
    }
    let rate = rate.clamp(-10, 10);
    let volume = volume.clamp(0, 100);
    let script = format!(
        "[Console]::InputEncoding = [System.Text.Encoding]::UTF8; \
         Add-Type -AssemblyName System.Speech; \
         $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
         $s.Rate = {rate}; $s.Volume = {volume}; \
         $t = [Console]::In.ReadToEnd(); \
         if ($t.Trim().Length -gt 0) {{ $s.Speak($t) }}"
    );
    let wide: Vec<u8> = script
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect();
    let encoded = base64_encode(&wide);
    let mut command = Command::new("powershell");
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-EncodedCommand",
            &encoded,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn().map_err(|err| format!("启动语音引擎失败：{err}"))?;
    if let Some(mut pipe) = child.stdin.take() {
        let _ = pipe.write_all(text.as_bytes());
    }
    // 不等待：朗读可能要几秒，脚本先返回
    Ok(())
}

// ---------------------------------------------------------------------------
// 扩展之间的调用（`runany.extensions.list / call`）
// ---------------------------------------------------------------------------

/// 列出所有已启用、且是脚本、没有加载错误的扩展（给 `runany.extensions.list`）。
pub fn extensions_list() -> Vec<serde_json::Value> {
    crate::extensions::list()
        .into_iter()
        .filter(|ext| ext.enabled && ext.error.is_none())
        .map(|ext| {
            serde_json::json!({
                "id": ext.id(),
                "name": ext.name(),
                "version": ext.manifest.version,
                "description": ext.manifest.description,
                "script": ext.is_script(),
                "provides": ext.manifest.provides,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_match_known_vectors() {
        assert_eq!(hash_hex("md5", b"").unwrap(), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hash_hex("md5", b"abc").unwrap(), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(hash_hex("sha1", b"abc").unwrap(), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            hash_hex("sha256", b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hash_hex("sha512", b"abc").unwrap(),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
        assert_eq!(
            hmac_hex("sha256", b"key", b"The quick brown fox jumps over the lazy dog").unwrap(),
            "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
        );
    }

    #[test]
    fn uuid_and_random_shape() {
        let id = uuid_v4();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert_eq!(random_bytes(8, "hex").unwrap().len(), 16);
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
    }

    #[test]
    fn zip_roundtrip() {
        let dir = std::env::temp_dir().join(format!("runany-zip-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, "你好，RunAny 扩展！").unwrap();
        std::fs::write(&b, "hello world hello world hello world hello world").unwrap();
        let archive = dir.join("out.zip");
        let count = zip_create(
            &archive,
            &[
                ("sub/a.txt".to_string(), a.display().to_string()),
                ("b.txt".to_string(), b.display().to_string()),
            ],
        )
        .unwrap();
        assert_eq!(count, 2);
        let list = zip_list(&archive).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["name"], "sub/a.txt");
        let out = dir.join("unzipped");
        let extracted = zip_extract(&archive, &out).unwrap();
        assert_eq!(extracted, 2);
        assert_eq!(std::fs::read_to_string(out.join("sub/a.txt")).unwrap(), "你好，RunAny 扩展！");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn safe_relative_rejects_traversal() {
        assert!(safe_relative("../evil.txt").is_none());
        assert!(safe_relative("a/../../b").is_none());
        assert!(safe_relative("C:/Windows/x").is_none());
        assert!(safe_relative("a/b.txt").is_some());
    }

    #[test]
    fn which_finds_cmd() {
        // cmd.exe 在任何 Windows 上都有
        assert!(which("cmd").is_some());
        assert!(which("definitely-not-a-real-program-xyz").is_none());
    }
}