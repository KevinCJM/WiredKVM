//! Darwin CommonCrypto selects the host's accelerated SHA-256 implementation.
use std::ffi::c_void;

// CommonCrypto/CommonDigest.h declares CC_SHA256_CTX as three arrays of CC_LONG.
#[repr(C)]
pub(crate) struct Sha256 {
    count: [u32; 2],
    hash: [u32; 8],
    buffer: [u32; 16],
}
#[link(name = "System")]
extern "C" {
    fn CC_SHA256_Init(context: *mut Sha256) -> i32;
    fn CC_SHA256_Update(context: *mut Sha256, data: *const c_void, size: u32) -> i32;
    fn CC_SHA256_Final(digest: *mut u8, context: *mut Sha256) -> i32;
}
impl Sha256 {
    pub(crate) fn new() -> Self {
        let mut result = Self {
            count: [0; 2],
            hash: [0; 8],
            buffer: [0; 16],
        };
        unsafe {
            CC_SHA256_Init(&mut result);
        }
        result
    }
    pub(crate) fn update(&mut self, data: impl AsRef<[u8]>) {
        for part in data.as_ref().chunks(u32::MAX as usize) {
            unsafe {
                CC_SHA256_Update(self, part.as_ptr().cast(), part.len() as u32);
            }
        }
    }
    pub(crate) fn finalize(mut self) -> [u8; 32] {
        let mut result = [0; 32];
        unsafe {
            CC_SHA256_Final(result.as_mut_ptr(), &mut self);
        }
        result
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Digest;
    #[test]
    fn native_matches_independent_sha256() {
        let data = (0..1_000_129).map(|n| (n % 251) as u8).collect::<Vec<_>>();
        let mut ctx = Sha256::new();
        for part in data.chunks(93_271) {
            ctx.update(part)
        }
        assert_eq!(
            ctx.finalize().as_slice(),
            sha2::Sha256::digest(&data).as_slice()
        );
        assert_eq!(
            Sha256::new().finalize().as_slice(),
            sha2::Sha256::digest([]).as_slice()
        );
    }
}
