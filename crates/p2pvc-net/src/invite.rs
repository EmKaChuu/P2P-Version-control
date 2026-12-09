//! Invite codes (idea of Funicular's `inviteCode.js`): a short text that carries a public key, optionally a
//! repository id, and a checksum that catches typos.
//!
//! Format: `p2pvc1-` followed by lowercase base32 (RFC 4648 alphabet, no padding) of
//! `version(1) | flags(1) | peer key(32) | [repo id(32)] | [genesis commit id(32)] | checksum(4)`, in dash-separated
//! groups of 8. The checksum is the first 4 bytes of `BLAKE3("p2pvc/invite/v1" | body)`.
//!
//! Version 1 has no genesis; version 2 may carry the repository's genesis (root) commit id, which a clone pins before
//! fetching anything (no trust-on-first-use). Codes without a genesis are still written as version 1 and both versions
//! are decoded.

use crate::util::{hex, unhex32};
use crate::{Error, Result};

const PREFIX: &str = "p2pvc1-";
const VERSION_1: u8 = 1;
const VERSION_2: u8 = 2;
const FLAG_REPO: u8 = 1;
const FLAG_GENESIS: u8 = 2;
const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    /// Public key of the inviter.
    pub peer: [u8; 32],
    /// Repository to join, if the invite is for one.
    pub repo: Option<[u8; 32]>,
    /// Genesis (root) commit id of that repository (needs `repo`; version 2 codes only).
    pub genesis: Option<[u8; 32]>,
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
        // A genesis only makes sense together with a repository.
        let genesis = self.genesis.filter(|_| self.repo.is_some());
        let flags = if self.repo.is_some() { FLAG_REPO } else { 0 } | if genesis.is_some() { FLAG_GENESIS } else { 0 };
        let mut body = vec![if genesis.is_some() { VERSION_2 } else { VERSION_1 }, flags];
        body.extend_from_slice(&self.peer);
        if let Some(repo) = &self.repo {
            body.extend_from_slice(repo);
        }
        if let Some(genesis) = &genesis {
            body.extend_from_slice(genesis);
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
        let allowed = match body[0] {
            VERSION_1 => FLAG_REPO,
            VERSION_2 => FLAG_REPO | FLAG_GENESIS,
            v => return Err(Error::msg(format!("unsupported invite code version {v}"))),
        };
        let has_repo = body[1] & FLAG_REPO != 0;
        let has_genesis = body[1] & FLAG_GENESIS != 0;
        let expected = 2 + 32 + if has_repo { 32 } else { 0 } + if has_genesis { 32 } else { 0 };
        if body[1] & !allowed != 0 || (has_genesis && !has_repo) || body.len() != expected {
            return Err(bad());
        }
        let peer: [u8; 32] = body[2..34].try_into().expect("32 bytes");
        let repo = has_repo.then(|| body[34..66].try_into().expect("32 bytes"));
        let genesis = has_genesis.then(|| body[66..98].try_into().expect("32 bytes"));
        Ok(Invite { peer, repo, genesis })
    }

    pub fn peer_id(&self) -> String {
        hex(&self.peer)
    }

    pub fn repo_id(&self) -> Option<String> {
        self.repo.as_ref().map(|r| hex(r))
    }

    pub fn genesis_id(&self) -> Option<String> {
        self.genesis.as_ref().map(|g| hex(g))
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
            let invite = Invite { peer, repo, genesis: None };
            let code = invite.encode();
            assert!(code.starts_with("p2pvc1-"));
            assert_eq!(Invite::parse(&code).unwrap(), invite);
            // case, whitespace and dashes do not matter
            assert_eq!(Invite::parse(&format!("  {}  ", code.to_uppercase().replace('-', "- "))).unwrap(), invite);
        }
        assert_eq!(parse_peer(&hex(&peer)).unwrap(), peer);
        assert_eq!(parse_peer(&Invite { peer, repo: None, genesis: None }.encode()).unwrap(), peer);
    }

    #[test]
    fn genesis_roundtrip_and_old_codes_still_decode() {
        let with = Invite { peer: [7; 32], repo: Some([9; 32]), genesis: Some([5; 32]) };
        let code = with.encode();
        assert_eq!(Invite::parse(&code).unwrap(), with);
        assert_eq!(with.genesis_id().unwrap(), hex(&[5; 32]));
        // without a genesis the code stays version 1 (what older builds wrote and read)
        let old = Invite { peer: [7; 32], repo: Some([9; 32]), genesis: None };
        let old_code = old.encode();
        assert!(old_code.len() < code.len());
        assert_eq!(Invite::parse(&old_code).unwrap().genesis, None);
        // a genesis without a repository is dropped on encoding
        let lone = Invite { peer: [7; 32], repo: None, genesis: Some([5; 32]) };
        assert_eq!(Invite::parse(&lone.encode()).unwrap().genesis, None);
    }

    #[test]
    fn genesis_flag_is_rejected_in_version_1_codes() {
        // hand-built v1 body that claims a genesis
        let mut body = vec![VERSION_1, FLAG_REPO | FLAG_GENESIS];
        body.extend_from_slice(&[1; 32 * 3]);
        let sum = checksum(&body);
        body.extend_from_slice(&sum);
        assert!(Invite::parse(&format!("{PREFIX}{}", base32_encode(&body))).is_err());
    }

    #[test]
    fn checksum_catches_typos_and_garbage() {
        let code = Invite { peer: [1; 32], repo: Some([2; 32]), genesis: None }.encode();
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
