//! Invite codes (idea of Funicular's `inviteCode.js`): a short text that carries a public key, optionally a
//! repository id, and a checksum that catches typos.
//!
//! Format: `p2pvc1-` followed by lowercase base32 (RFC 4648 alphabet, no padding) of
//! `version(1) | flags(1) | peer key(32) | [repo id(32)] | checksum(4)`, in dash-separated groups of 8.
//! The checksum is the first 4 bytes of `BLAKE3("p2pvc/invite/v1" | body)`.

use crate::util::{hex, unhex32};
use crate::{Error, Result};

const PREFIX: &str = "p2pvc1-";
const VERSION: u8 = 1;
const FLAG_REPO: u8 = 1;
const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    /// Public key of the inviter.
    pub peer: [u8; 32],
    /// Repository to join, if the invite is for one.
    pub repo: Option<[u8; 32]>,
}

fn checksum(body: &[u8]) -> [u8; 4] {
    let mut h = blake3::Hasher::new();
    h.update(b"p2pvc/invite/v1");
    h.update(body);
    h.finalize().as_bytes()[..4].try_into().expect("4 bytes")
}

fn base32_encode(data: &[u8]) -> String {
    let mut out = String::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for &b in data {
        acc = acc << 8 | u32::from(b);
        bits += 8;
        while bits >= 5 {
            out.push(ALPHABET[(acc >> (bits - 5) & 31) as usize] as char);
            bits -= 5;
        }
    }
    if bits > 0 {
        out.push(ALPHABET[(acc << (5 - bits) & 31) as usize] as char);
    }
    out
}

fn base32_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = ALPHABET.iter().position(|&a| a == c)? as u32;
        acc = acc << 5 | v;
        bits += 5;
        if bits >= 8 {
            out.push((acc >> (bits - 8) & 0xff) as u8);
            bits -= 8;
        }
    }
    // Leftover bits are padding and must be zero (canonical encoding).
    (acc & ((1 << bits) - 1) == 0).then_some(out)
}

impl Invite {
    pub fn encode(&self) -> String {
        let mut body = vec![VERSION, if self.repo.is_some() { FLAG_REPO } else { 0 }];
        body.extend_from_slice(&self.peer);
        if let Some(repo) = &self.repo {
            body.extend_from_slice(repo);
        }
        let sum = checksum(&body);
        body.extend_from_slice(&sum);
        let text = base32_encode(&body);
        let groups: Vec<&str> = text.as_bytes().chunks(8).map(|c| std::str::from_utf8(c).expect("ascii")).collect();
        format!("{PREFIX}{}", groups.join("-"))
    }

    pub fn parse(code: &str) -> Result<Invite> {
        let bad = || Error::msg("not a valid invite code");
        let lower = code.trim().to_ascii_lowercase();
        let rest = lower.strip_prefix(PREFIX).ok_or_else(bad)?;
        let compact: String = rest.chars().filter(|c| *c != '-' && !c.is_whitespace()).collect();
        let bytes = base32_decode(&compact).ok_or_else(bad)?;
        if bytes.len() < 2 + 32 + 4 {
            return Err(bad());
        }
        let (body, sum) = bytes.split_at(bytes.len() - 4);
        if checksum(body) != sum {
            return Err(Error::msg("invite code checksum mismatch (typo?)"));
        }
        if body[0] != VERSION {
            return Err(Error::msg(format!("unsupported invite code version {}", body[0])));
        }
        let has_repo = body[1] & FLAG_REPO != 0;
        if body[1] & !FLAG_REPO != 0 || body.len() != 2 + 32 + if has_repo { 32 } else { 0 } {
            return Err(bad());
        }
        let peer: [u8; 32] = body[2..34].try_into().expect("32 bytes");
        let repo = has_repo.then(|| body[34..66].try_into().expect("32 bytes"));
        Ok(Invite { peer, repo })
    }

    pub fn peer_id(&self) -> String {
        hex(&self.peer)
    }

    pub fn repo_id(&self) -> Option<String> {
        self.repo.as_ref().map(|r| hex(r))
    }
}

/// A friend id from either an invite code or a bare 64-character hex public key.
pub fn parse_peer(input: &str) -> Result<[u8; 32]> {
    let input = input.trim();
    if let Some(key) = unhex32(input) {
        return Ok(key);
    }
    Ok(Invite::parse(input)?.peer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_with_and_without_repo() {
        let peer = [7u8; 32];
        for repo in [None, Some([9u8; 32])] {
            let invite = Invite { peer, repo };
            let code = invite.encode();
            assert!(code.starts_with("p2pvc1-"));
            assert_eq!(Invite::parse(&code).unwrap(), invite);
            // case, whitespace and dashes do not matter
            assert_eq!(Invite::parse(&format!("  {}  ", code.to_uppercase().replace('-', "- "))).unwrap(), invite);
        }
        assert_eq!(parse_peer(&hex(&peer)).unwrap(), peer);
        assert_eq!(parse_peer(&Invite { peer, repo: None }.encode()).unwrap(), peer);
    }

    #[test]
    fn checksum_catches_typos_and_garbage() {
        let code = Invite { peer: [1; 32], repo: Some([2; 32]) }.encode();
        // change one data character
        let mut chars: Vec<char> = code.chars().collect();
        let at = chars.iter().position(|c| *c != '-').map(|_| 12).unwrap();
        chars[at] = if chars[at] == 'a' { 'b' } else { 'a' };
        let typo: String = chars.into_iter().collect();
        assert!(Invite::parse(&typo).unwrap_err().to_string().contains("checksum"));
        for bad in ["", "p2pvc1-", "p2pvc1-abcd", "p2pvc2-aaaa", "hello", "p2pvc1-!!!!!!!!"] {
            assert!(Invite::parse(bad).is_err(), "{bad}");
        }
        // truncated
        assert!(Invite::parse(&code[..code.len() - 9]).is_err());
    }
}
