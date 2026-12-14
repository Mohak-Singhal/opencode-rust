//! permessage-deflate (RFC 7692): the outbound [`Compressor`] and inbound [`Decompressor`].

use super::DeflateParams;

pub(super) const TRAILER: [u8; 4] = [0x00, 0x00, 0xff, 0xff];

/// The outbound half of permessage-deflate (`PerMessageDeflate.compress`, client side).
pub struct Compressor {
    stream: flate2::Compress,
    reset: bool,
}

impl Compressor {
    pub fn new(params: DeflateParams) -> Self {
        // zlib refuses an 8-bit window for raw deflate; a peer that negotiated 8 bits can decode 9-bit output.
        let bits = params.client_max_window_bits.clamp(9, 15);
        Self {
            stream: flate2::Compress::new_with_window_bits(
                flate2::Compression::new(6),
                false,
                bits,
            ),
            reset: params.client_no_context_takeover,
        }
    }

    /// One message, compressed with a sync flush and the `00 00 ff ff` tail removed.
    pub fn compress(&mut self, input: &[u8]) -> Result<Vec<u8>, String> {
        let mut out: Vec<u8> = Vec::with_capacity(input.len() / 2 + 64);
        let mut consumed = 0;
        loop {
            if out.capacity() - out.len() < 4096 {
                out.reserve(4096);
            }
            let before = self.stream.total_in();
            let status = self
                .stream
                .compress_vec(&input[consumed..], &mut out, flate2::FlushCompress::Sync)
                .map_err(|e| e.to_string())?;
            consumed += (self.stream.total_in() - before) as usize;
            // Done once every byte went in and the flush did not fill the output.
            if consumed == input.len()
                && (out.len() < out.capacity() || status == flate2::Status::BufError)
            {
                break;
            }
        }
        if out.ends_with(&TRAILER) {
            out.truncate(out.len() - 4);
        }
        if self.reset {
            self.stream.reset();
        }
        Ok(out)
    }
}

/// The inbound half of permessage-deflate (`PerMessageDeflate.decompress`, client side).
pub struct Decompressor {
    stream: flate2::Decompress,
    reset: bool,
}

/// A message that could not be inflated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InflateError {
    Invalid,
    TooLarge,
}

impl Decompressor {
    pub fn new(params: DeflateParams) -> Self {
        // A larger window decodes any smaller one (raw inflate takes 9 to 15 here).
        let bits = params.server_max_window_bits.clamp(9, 15);
        Self {
            stream: flate2::Decompress::new_with_window_bits(false, bits),
            reset: params.server_no_context_takeover,
        }
    }

    /// One message (the `00 00 ff ff` tail restored), at most `max` bytes once inflated.
    pub fn decompress(&mut self, input: &[u8], max: usize) -> Result<Vec<u8>, InflateError> {
        let mut data = Vec::with_capacity(input.len() + 4);
        data.extend_from_slice(input);
        data.extend_from_slice(&TRAILER);
        let mut out: Vec<u8> = Vec::with_capacity((input.len() * 4).clamp(4096, 128 * 1024));
        let mut consumed = 0;
        let mut ended = false;
        loop {
            if out.capacity() - out.len() < 4096 {
                out.reserve(out.capacity().max(4096));
            }
            let before = self.stream.total_in();
            let status = self
                .stream
                .decompress_vec(&data[consumed..], &mut out, flate2::FlushDecompress::Sync)
                .map_err(|_| InflateError::Invalid)?;
            consumed += (self.stream.total_in() - before) as usize;
            if out.len() > max {
                return Err(InflateError::TooLarge);
            }
            match status {
                flate2::Status::StreamEnd => {
                    ended = true;
                    break;
                }
                // No progress possible: finished when every byte went in, stuck otherwise.
                flate2::Status::BufError if consumed == data.len() => break,
                flate2::Status::BufError => return Err(InflateError::Invalid),
                flate2::Status::Ok => {}
            }
            if consumed == data.len() && out.len() < out.capacity() {
                break;
            }
        }
        // RFC 7692 section 7.2.3: a final block ends this DEFLATE stream; the next message starts a new one.
        if ended || self.reset {
            self.stream.reset(false);
        }
        Ok(out)
    }
}
