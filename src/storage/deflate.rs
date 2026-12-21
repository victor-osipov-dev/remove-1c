//! Pure-std raw DEFLATE codec (RFC 1951, no zlib/gzip wrapper).
//!
//! 1C stores `CONFIG` and compressed `PARAMS` blobs as raw DEFLATE streams:
//! `zlib.decompress(data, -15)` in Python inflates them; there is no zlib
//! header or Adler-32 trailer. The decoder supports all three RFC 1951 block
//! types: stored (BTYPE=00), fixed Huffman (01) and dynamic Huffman (10). The
//! encoder emits stored blocks and LZ77-compressed fixed-Huffman blocks, and
//! [`encode`] keeps whichever is smaller.

use std::io::Read;
use flate2::{Decompress, FlushDecompress, Status};

const MAX_OUTPUT: usize = 64 * 1024 * 1024;
/// Maximum payload of one stored block (LEN is a little-endian u16).
const STORED_BLOCK_MAX: usize = 0xFFFF;

/// Encode `bytes` as a raw DEFLATE stream (RFC 1951, no zlib/gzip wrapper).
///
/// This is [`encode_best`]: it emits whichever of the stored and fixed-Huffman
/// encodings is smaller, so the result is never larger than the stored form and
/// every conforming DEFLATE decoder accepts it, including [`inflate_raw`].
pub fn encode(bytes: &[u8]) -> Vec<u8> {
    encode_best(bytes)
}

/// Encode `bytes` with the smaller of [`encode_stored`] and [`encode_fixed`].
///
/// Ties prefer the stored block: it decodes without Huffman table lookups.
pub fn encode_best(bytes: &[u8]) -> Vec<u8> {
    let stored = encode_stored(bytes);
    let fixed = encode_fixed(bytes);
    if fixed.len() < stored.len() {
        fixed
    } else {
        stored
    }
}

/// Encode `bytes` as stored DEFLATE blocks (`BFINAL`/`BTYPE=00` + `LEN`/`NLEN`).
///
/// Empty input becomes a single final empty block, so the output is always a
/// complete stream.
pub fn encode_stored(bytes: &[u8]) -> Vec<u8> {
    let blocks = bytes.len().div_ceil(STORED_BLOCK_MAX).max(1);
    let mut out = Vec::with_capacity(bytes.len() + blocks * 5);
    if bytes.is_empty() {
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
        return out;
    }
    let mut chunks = bytes.chunks(STORED_BLOCK_MAX).peekable();
    while let Some(chunk) = chunks.next() {
        // Bits are written LSB first: BFINAL in bit 0, BTYPE=00 in bits 1..3,
        // the rest of the byte is padding up to the next byte boundary.
        out.push(if chunks.peek().is_none() { 0x01 } else { 0x00 });
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    out
}

/// Shortest LZ77 match the encoder will emit.
const MIN_MATCH: usize = 3;
/// Longest LZ77 match DEFLATE can express.
const MAX_MATCH: usize = 258;
/// Back-reference window of DEFLATE.
const WINDOW_SIZE: usize = 32_768;
/// Hash table size (2^HASH_BITS entries) for 3-byte sequences.
const HASH_BITS: u32 = 15;
const HASH_SIZE: usize = 1 << HASH_BITS;
/// How many hash-chain candidates to inspect before settling for the best match.
const MAX_CHAIN: usize = 64;
/// Sentinel for "no position" in the LZ77 hash chains.
const NONE: u32 = u32::MAX;

/// Encode `bytes` as one final fixed-Huffman block (BTYPE=01) with LZ77
/// back-references.
///
/// The whole input goes into a single block, so the output is a complete
/// stream. Match finding is greedy: the longest match in a 32 KiB window wins,
/// capped at 258 bytes.
pub fn encode_fixed(bytes: &[u8]) -> Vec<u8> {
    let tokens = lz77_tokens(bytes);
    let mut writer = BitWriter::new();
    writer.write_bits(1, 1); // BFINAL
    writer.write_bits(1, 2); // BTYPE=01, fixed Huffman
    for token in tokens {
        match token {
            Token::Literal(byte) => {
                let (code, len) = fixed_lit_code(u16::from(byte));
                writer.write_code(code, len);
            }
            Token::Match { length, distance } => {
                let (symbol, extra_bits, extra) = length_code(length);
                let (code, len) = fixed_lit_code(symbol);
                writer.write_code(code, len);
                writer.write_bits(u32::from(extra), extra_bits);
                let (symbol, extra_bits, extra) = distance_code(distance);
                writer.write_code(symbol, 5);
                writer.write_bits(u32::from(extra), extra_bits);
            }
        }
    }
    let (code, len) = fixed_lit_code(256); // end of block
    writer.write_code(code, len);
    writer.finish()
}

/// One LZ77 token of the encoded stream.
enum Token {
    Literal(u8),
    Match { length: usize, distance: usize },
}

/// Greedy LZ77 parse of `bytes` using a hash chain of 3-byte sequences.
fn lz77_tokens(data: &[u8]) -> Vec<Token> {
    if data.len() > u32::MAX as usize {
        // Positions are u32; for absurd inputs fall back to literals only.
        return data.iter().map(|&b| Token::Literal(b)).collect();
    }
    let mut tokens = Vec::with_capacity(data.len());
    let mut head = vec![NONE; HASH_SIZE];
    let mut prev = vec![NONE; data.len()];
    let mut pos = 0usize;
    while pos < data.len() {
        let (length, distance) = longest_match(&head, &prev, data, pos);
        if length >= MIN_MATCH {
            tokens.push(Token::Match { length, distance });
            let end = pos + length;
            while pos < end {
                insert_position(&mut head, &mut prev, data, pos);
                pos += 1;
            }
        } else {
            tokens.push(Token::Literal(data[pos]));
            insert_position(&mut head, &mut prev, data, pos);
            pos += 1;
        }
    }
    tokens
}

/// Hash the 3 bytes at `pos`; the caller guarantees `pos + 3 <= data.len()`.
fn hash3(data: &[u8], pos: usize) -> usize {
    let word = u32::from(data[pos])
        | (u32::from(data[pos + 1]) << 8)
        | (u32::from(data[pos + 2]) << 16);
    (word.wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize
}

/// Push `pos` onto the hash chain of its 3-byte prefix.
fn insert_position(head: &mut [u32], prev: &mut [u32], data: &[u8], pos: usize) {
    if pos + MIN_MATCH <= data.len() {
        let hash = hash3(data, pos);
        prev[pos] = head[hash];
        head[hash] = pos as u32;
    }
}

/// Longest match for `pos` among earlier positions in the window.
///
/// Returns `(length, distance)`, or `(0, 0)` when no match of at least
/// [`MIN_MATCH`] bytes exists.
fn longest_match(head: &[u32], prev: &[u32], data: &[u8], pos: usize) -> (usize, usize) {
    let max_len = MAX_MATCH.min(data.len() - pos);
    if max_len < MIN_MATCH {
        return (0, 0);
    }
    let mut candidate = head[hash3(data, pos)];
    let mut best_len = 0usize;
    let mut best_dist = 0usize;
    let mut chain = MAX_CHAIN;
    while candidate != NONE && chain > 0 {
        let cand = candidate as usize;
        let distance = pos - cand;
        if distance > WINDOW_SIZE {
            // Chains are ordered by decreasing position, so every older
            // candidate is further away too.
            break;
        }
        if best_len < max_len && data[cand + best_len] == data[pos + best_len] {
            let mut len = 0usize;
            while len < max_len && data[cand + len] == data[pos + len] {
                len += 1;
            }
            if len > best_len {
                best_len = len;
                best_dist = distance;
                if len >= max_len {
                    break;
                }
            }
        }
        candidate = prev[cand];
        chain -= 1;
    }
    if best_len >= MIN_MATCH {
        (best_len, best_dist)
    } else {
        (0, 0)
    }
}

/// Fixed-Huffman literal/length code for `symbol` (RFC 1951 3.2.6).
fn fixed_lit_code(symbol: u16) -> (u16, u8) {
    match symbol {
        0..=143 => (0x30 + symbol, 8),
        144..=255 => (0x190 + symbol - 144, 9),
        256..=279 => (symbol - 256, 7),
        _ => (0xC0 + symbol - 280, 8),
    }
}

/// Length symbol, extra-bit count and extra-bit value for a match `length`.
fn length_code(length: usize) -> (u16, u8, u16) {
    for i in (0..LEN_BASE.len()).rev() {
        if length >= LEN_BASE[i] as usize {
            return (
                257 + i as u16,
                LEN_EXTRA[i],
                (length - LEN_BASE[i] as usize) as u16,
            );
        }
    }
    // The matcher never produces lengths below MIN_MATCH.
    (257, 0, 0)
}

/// Distance symbol, extra-bit count and extra-bit value for `distance`.
fn distance_code(distance: usize) -> (u16, u8, u16) {
    for i in (0..DIST_BASE.len()).rev() {
        if distance >= DIST_BASE[i] as usize {
            return (
                i as u16,
                DIST_EXTRA[i],
                (distance - DIST_BASE[i] as usize) as u16,
            );
        }
    }
    (0, 0, 0)
}

/// Bit sink that packs values least significant bit first, as DEFLATE expects.
struct BitWriter {
    out: Vec<u8>,
    bits: u32,
    count: u8,
}

impl BitWriter {
    fn new() -> BitWriter {
        BitWriter {
            out: Vec::new(),
            bits: 0,
            count: 0,
        }
    }

    /// Append the low `count` bits of `value`, least significant bit first.
    ///
    /// Used for block headers, extra bits and stored lengths. `count` is at
    /// most 13 here, so the accumulator cannot overflow.
    fn write_bits(&mut self, value: u32, count: u8) {
        let mask = if count == 0 { 0 } else { (1u32 << count) - 1 };
        self.bits |= (value & mask) << self.count;
        self.count += count;
        while self.count >= 8 {
            self.out.push((self.bits & 0xFF) as u8);
            self.bits >>= 8;
            self.count -= 8;
        }
    }

    /// Append a Huffman code, most significant bit of the code first.
    fn write_code(&mut self, code: u16, len: u8) {
        let mut reversed = 0u16;
        let mut remaining = code;
        for _ in 0..len {
            reversed = (reversed << 1) | (remaining & 1);
            remaining >>= 1;
        }
        self.write_bits(u32::from(reversed), len);
    }

    /// Pad the final byte with zero bits and return the stream.
    fn finish(mut self) -> Vec<u8> {
        if self.count > 0 {
            self.out.push((self.bits & 0xFF) as u8);
        }
        self.out
    }
}

/// Inflate a raw DEFLATE stream (RFC 1951).
pub fn inflate_raw(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut dec = Decompress::new(false);
    let mut out: Vec<u8> = Vec::with_capacity((data.len().saturating_mul(3)).min(MAX_OUTPUT));
    loop {
        let before_in = dec.total_in() as usize;
        let before_out = dec.total_out();
        if out.len() >= MAX_OUTPUT {
            return Err("DEFLATE output exceeds size limit".to_string());
        }
        // `decompress_vec` grows `out`; give it room so the loop usually
        // finishes in one or two calls.
        out.reserve((MAX_OUTPUT - out.len()).min(64 * 1024));
        let status = dec
            .decompress_vec(&data[before_in..], &mut out, FlushDecompress::None)
            .map_err(|e| format!("DEFLATE error: {}", e))?;
        if out.len() > MAX_OUTPUT {
            return Err("DEFLATE output exceeds size limit".to_string());
        }
        match status {
            Status::StreamEnd => return Ok(out),
            Status::Ok | Status::BufError => {
                let consumed = dec.total_in() as usize - before_in;
                let produced = dec.total_out() - before_out;
                if consumed == 0 && produced == 0 {
                    return Err("unexpected end of DEFLATE stream".to_string());
                }
            }
        }
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
    131, 163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
    13, 13,
];

// ---------------------------------------------------------------------------
// Streaming inflater
// ---------------------------------------------------------------------------

/// Compressed bytes are read from the source in chunks of this size.
const STREAM_INPUT_CHUNK: usize = 64 * 1024;
/// Inflated bytes are produced in chunks of this size.
const STREAM_OUTPUT_CHUNK: usize = 64 * 1024;

/// Streaming raw-DEFLATE decoder: implements [`Read`] over the inflated bytes
/// while keeping only fixed-size input and output buffers in memory, so
/// arbitrarily large streams (multi-GB `.dt` dumps) can be decoded.
pub struct Inflater<R: Read> {
    src: R,
    dec: Decompress,
    in_buf: Vec<u8>,
    in_pos: usize,
    in_len: usize,
    out_buf: Vec<u8>,
    out_pos: usize,
    out_len: usize,
    limit: Option<u64>,
    src_eof: bool,
    done: bool,
}

impl<R: Read> Inflater<R> {
    pub fn new(src: R) -> Self {
        Inflater {
            src,
            dec: Decompress::new(false),
            in_buf: vec![0u8; STREAM_INPUT_CHUNK],
            in_pos: 0,
            in_len: 0,
            out_buf: vec![0u8; STREAM_OUTPUT_CHUNK],
            out_pos: 0,
            out_len: 0,
            limit: None,
            src_eof: false,
            done: false,
        }
    }

    /// Same as [`Inflater::new`] but stops with an error once more than
    /// `limit` bytes have been produced.
    pub fn with_limit(src: R, limit: u64) -> Self {
        let mut inflater = Inflater::new(src);
        inflater.limit = Some(limit);
        inflater
    }

    fn refill(&mut self) -> std::io::Result<()> {
        self.out_pos = 0;
        self.out_len = 0;
        while self.out_len == 0 {
            if self.done {
                return Ok(());
            }
            if self.in_pos == self.in_len && !self.src_eof {
                let n = self.src.read(&mut self.in_buf)?;
                if n == 0 {
                    self.src_eof = true;
                } else {
                    self.in_pos = 0;
                    self.in_len = n;
                }
            }
            let before_in = self.dec.total_in();
            let before_out = self.dec.total_out();
            let status = self
                .dec
                .decompress(
                    &self.in_buf[self.in_pos..self.in_len],
                    &mut self.out_buf,
                    FlushDecompress::None,
                )
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            let consumed = (self.dec.total_in() - before_in) as usize;
            let produced = (self.dec.total_out() - before_out) as usize;
            self.in_pos += consumed;
            self.out_len = produced;
            if let Some(limit) = self.limit {
                if self.dec.total_out() > limit {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "DEFLATE output exceeds size limit",
                    ));
                }
            }
            match status {
                Status::StreamEnd => {
                    self.done = true;
                    return Ok(());
                }
                Status::Ok | Status::BufError => {
                    if consumed == 0 && produced == 0 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "unexpected end of DEFLATE stream",
                        ));
                    }
                    // No more compressed bytes: the next pass lets the
                    // decompressor report `StreamEnd` or truncation.
                    if self.src_eof && self.in_pos == self.in_len && produced == 0 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "unexpected end of DEFLATE stream",
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

impl<R: Read> Read for Inflater<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.out_pos == self.out_len {
            self.refill()?;
            if self.out_len == 0 {
                return Ok(0);
            }
        }
        let n = (self.out_len - self.out_pos).min(buf.len());
        buf[..n].copy_from_slice(&self.out_buf[self.out_pos..self.out_pos + n]);
        self.out_pos += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_hex(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn inflates_stored_block() {
        // Python: zlib.compressobj(level=0, wbits=-15) on "stored-block-test"
        let compressed = decode_hex("011100eeff73746f7265642d626c6f636b2d74657374");
        assert_eq!(inflate_raw(&compressed).unwrap(), b"stored-block-test");
    }

    #[test]
    fn inflates_fixed_huffman_block() {
        // Python: zlib.compressobj(level=6, wbits=-15, strategy=zlib.Z_FIXED)
        let compressed = decode_hex(
            "4bcbac484d51c8284d4bcb4dcc5348cac94fce5628492d2e513030343236313533b7b00400",
        );
        assert_eq!(
            inflate_raw(&compressed).unwrap(),
            b"fixed huffman block test 0123456789"
        );
    }

    #[test]
    fn inflates_dynamic_huffman_block() {
        // Python: zlib.compressobj(level=9, wbits=-15) on a 1240-byte synthetic
        // text with varied word frequencies; block header BTYPE=2 (dynamic).
        let original = "lambda alphaalpha epsilon delta mu lambdalambda iota kappa alpha beta deltadelta kappa iota mumu mumu eta thetatheta epsilon gammagamma eta epsilon delta beta eta zeta kappa alphaalpha thetatheta beta betabeta epsilonepsilon kappa kappa mu alphaalpha delta beta beta epsilon lambda gamma zeta lambda mumu lambda kappakappa gammagamma mu gamma eta lambdalambda iota lambda alpha alpha eta beta kappakappa zeta lambda etaeta theta epsilon deltadelta iotaiota epsilonepsilon kappa kappa zeta gammagamma theta alpha gammagamma gammagamma etaeta beta etaeta thetatheta epsilonepsilon alphaalpha mu lambdalambda epsilonepsilon zeta epsilon gamma alphaalpha mu iota iota lambda lambdalambda kappa gamma gammagamma iota kappa theta beta epsilon alpha kappa betabeta theta iota gammagamma thetatheta gamma iotaiota eta iotaiota mu mu etaeta lambda thetatheta theta delta beta alphaalpha iota kappa alpha mumu alpha beta zeta iota epsilonepsilon theta iota mumu kappa delta eta beta lambda zeta eta mu lambdalambda lambda alpha mu beta delta iota gamma gamma theta beta iota alphaalpha iota beta gamma theta delta alpha eta eta theta etaeta mumu lambdalambda theta delta delta kappakappa iota mu alpha kappa iotaiota gamma iota gamma kappa lambda eta";
        let compressed = decode_hex("7d545b8ec3200cbc8aaf062a6aa3856da4b63f39fd92190303a9f62316f2636c8fede450e22d58c8fb234058da5f5b7efeda2de577b0f2b10c174adb9e55f913f6dd632ca6aa802f0368835bf9d46888d3e7fda812a2a7b887520284a99a40003ebf23cd299957e0621351501a1803296b2582206934d0fb65714cee1ab4e26f001255baa8f6d1ce95b72c64bbecd9055073d667276f2688e59fb8c0fea76de0499504637e51cfd3483282efe36ba984d2755b16cfe332fc25189d2855139ad0adc5ca4aca3e4cd5b9b9ef08fd10b8f242d34026b9ca3496bad1e2a54928a52c97b478b91eac941cd2d1eb5aa8938a11431066e93d7b3147bb9c751cd3fe55e3b85de1c2744962cfba7611074ddaf1d86a595b5225e7a3ac79a0fc3da65fc834c03e03993c9fb48fa3f903");
        assert_eq!(compressed[0] >> 1 & 3, 2, "vector must be dynamic Huffman");
        assert_eq!(inflate_raw(&compressed).unwrap(), original.as_bytes());
    }

    #[test]
    fn inflates_real_config_root_blob() {
        // Raw DEFLATE blob from CONFIG row "root" of InfoBaseClone.
        let compressed = decode_hex(
            "7bbf7b7fb5918e699ab1815152b291ae5962b299ae89a589856e92a179b26e8a9959a2b16592a5899999b94e2d00",
        );
        let out = inflate_raw(&compressed).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "\u{feff}{2,5f302bc2-6ac6-4948-b17c-d66a39b94667,}"
        );
    }

    #[test]
    fn rejects_bad_streams() {
        assert!(inflate_raw(&[]).is_err());
        assert!(inflate_raw(&[0x07]).is_err()); // BTYPE=3 invalid
        assert!(inflate_raw(&[0x01, 0x00]).is_err()); // truncated stored block
    }

    /// `Read` that hands out at most `step` bytes per call, so the streaming
    /// inflater has to handle block headers split across chunk boundaries.
    struct ChunkedReader<'a> {
        data: &'a [u8],
        step: usize,
    }

    impl Read for ChunkedReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.data.len().min(buf.len()).min(self.step);
            buf[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            Ok(n)
        }
    }

    fn inflate_streaming(encoded: &[u8], step: usize) -> Result<Vec<u8>, String> {
        let mut stream = Inflater::new(ChunkedReader { data: encoded, step });
        let mut out = Vec::new();
        stream
            .read_to_end(&mut out)
            .map_err(|e| e.to_string())
            .map(|_| out)
    }

    #[test]
    fn streaming_inflater_matches_one_shot() {
        // Longer than the 32 KiB window so back-references span the ring.
        let original: String = "бухгалтерия accounting 12345 ".repeat(4000);
        for encoded in [
            encode(original.as_bytes()),
            encode_stored(original.as_bytes()),
            encode_fixed(original.as_bytes()),
        ] {
            for step in [1, 7, 1024, usize::MAX] {
                let out = inflate_streaming(&encoded, step).unwrap();
                assert_eq!(out, original.as_bytes(), "step {}", step);
            }
        }
    }

    #[test]
    fn streaming_inflater_reads_byte_by_byte_past_the_last_block() {
        let original = "final block boundary ".repeat(500);
        let encoded = encode(original.as_bytes());
        let mut stream = Inflater::new(ChunkedReader {
            data: &encoded,
            step: 5,
        });
        let mut out = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            let n = stream.read(&mut byte).unwrap();
            if n == 0 {
                break;
            }
            out.push(byte[0]);
        }
        assert_eq!(out, original.as_bytes());
    }

    #[test]
    fn streaming_inflater_rejects_truncated_and_oversized() {
        let encoded = encode(b"streaming limit test");
        let truncated = &encoded[..encoded.len() - 1];
        assert!(inflate_streaming(truncated, 5).is_err());

        let mut stream = Inflater::with_limit(ChunkedReader { data: &encoded, step: 3 }, 4);
        let mut out = Vec::new();
        let err = stream.read_to_end(&mut out).unwrap_err().to_string();
        assert!(err.contains("size limit"), "{}", err);
    }

    #[test]
    fn stored_encoder_round_trips_edge_lengths() {
        for len in [0usize, 1, 2, 250, 255, 256, 65534, 65535, 65536, 65537, 131_071] {
            let data: Vec<u8> = (0..len).map(|i| (i.wrapping_mul(31) ^ (i >> 3)) as u8).collect();
            let encoded = encode_stored(&data);
            assert_eq!(
                inflate_raw(&encoded).unwrap(),
                data,
                "round-trip failed for {} bytes",
                len
            );
            // `encode` now picks the best block type, so it is never larger
            // than the stored encoding.
            let best = encode(&data);
            assert!(best.len() <= encoded.len());
            assert_eq!(inflate_raw(&best).unwrap(), data);
        }
    }

    #[test]
    fn stored_encoder_round_trips_random_ish_patterns() {
        // xorshift-style deterministic pattern with runs and high bytes.
        let mut state = 0x1234_5678_9ABC_DEF0u64;
        let data: Vec<u8> = (0..70_000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 24) as u8
            })
            .collect();
        assert_eq!(inflate_raw(&encode(&data)).unwrap(), data);
    }

    #[test]
    fn stored_encoder_splits_large_input_into_blocks() {
        let data = vec![0xABu8; 65535 * 2 + 10];
        let encoded = encode_stored(&data);
        // Two full blocks plus a short final one, each with a 5-byte header.
        assert_eq!(encoded.len(), data.len() + 3 * 5);
        // First byte of each block header: 0x00 except the final 0x01.
        assert_eq!(encoded[0], 0x00);
        assert_eq!(encoded[65535 + 5], 0x00);
        assert_eq!(encoded[(65535 + 5) * 2], 0x01);
        assert_eq!(inflate_raw(&encoded).unwrap(), data);
    }

    /// Round-trip `data` through the fixed-Huffman encoder and check the
    /// stream starts with a final fixed-Huffman block header (BFINAL=1,
    /// BTYPE=01).
    fn round_trip_fixed(data: &[u8]) {
        let encoded = encode_fixed(data);
        assert_eq!(encoded[0] & 0b111, 0b011, "expected final fixed block");
        assert_eq!(inflate_raw(&encoded).unwrap(), data);
    }

    #[test]
    fn fixed_encoder_round_trips_empty_input() {
        round_trip_fixed(&[]);
    }

    #[test]
    fn fixed_encoder_round_trips_single_byte() {
        for byte in [0u8, b'A', 0xFF] {
            round_trip_fixed(&[byte]);
        }
    }

    #[test]
    fn fixed_encoder_round_trips_repetitive_text() {
        let data = b"the quick brown fox jumps over the lazy dog. ".repeat(400);
        round_trip_fixed(&data);
    }

    #[test]
    fn fixed_encoder_round_trips_1c_v8_text() {
        let module = concat!(
            "\u{feff}{2,5f302bc2-6ac6-4948-b17c-d66a39b94667,}\n",
            "Процедура Тест() Экспорт\n",
            "    Сообщить(\"Привет, мир\");\n",
            "    Для Каждого Стр Из Массив Цикл\n",
            "        Стр = Стр + \"!\";\n",
            "    КонецЦикла;\n",
            "КонецПроцедуры\n",
        );
        round_trip_fixed(module.repeat(120).as_bytes());
    }

    #[test]
    fn fixed_encoder_round_trips_binary_data() {
        let mut data: Vec<u8> = (0..=255u8).collect();
        let mut state = 0x00C0_FFEEu64;
        for _ in 0..5000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            data.push(state as u8);
        }
        round_trip_fixed(&data);
    }

    #[test]
    fn fixed_encoder_round_trips_large_input() {
        let unit = b"0123456789abcdef 1C:Enterprise configuration data {";
        let data: Vec<u8> = unit.iter().copied().cycle().take(200_000).collect();
        assert!(data.len() > 64 * 1024);
        round_trip_fixed(&data);
    }

    #[test]
    fn fixed_encoder_round_trips_long_distance_matches() {
        // A match whose distance is close to the 32 KiB window limit.
        let mut data = vec![0x5Au8; 40_000];
        data.extend_from_slice(b"marker");
        data.extend_from_slice(&vec![0x5Au8; 40_000]);
        round_trip_fixed(&data);
    }

    #[test]
    fn fixed_encoder_beats_stored_on_repetitive_text() {
        let data = b"agent-c deflate fixed huffman ".repeat(300);
        let fixed = encode_fixed(&data);
        let stored = encode_stored(&data);
        assert!(fixed.len() < stored.len());
        assert!(fixed.len() < data.len() / 4);
        assert_eq!(inflate_raw(&fixed).unwrap(), data);
    }

    #[test]
    fn fixed_encoder_round_trips_window_edge_distance() {
        // A non-repeating 32 KiB prefix followed by its copy forces matches at
        // the maximum legal distance (32768).
        let mut state = 0x9E37_79B9u64;
        let prefix: Vec<u8> = (0..WINDOW_SIZE)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect();
        let mut data = prefix.clone();
        data.extend_from_slice(&prefix);
        round_trip_fixed(&data);
    }

    #[test]
    fn encode_best_returns_smallest_candidate() {
        let samples: [&[u8]; 5] = [
            b"",
            b"x",
            b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            b"1C:Enterprise configuration {repeat me}",
            &[0x00, 0xFF, 0x13, 0x37, 0x42],
        ];
        for data in samples {
            let best = encode_best(data);
            let stored = encode_stored(data);
            let fixed = encode_fixed(data);
            assert!(
                best == stored || best == fixed,
                "encode_best is not one of the candidates"
            );
            assert_eq!(best.len(), stored.len().min(fixed.len()));
            assert_eq!(inflate_raw(&best).unwrap(), data);
        }
    }
}
