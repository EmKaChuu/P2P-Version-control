# Funicular — moduły do ponownego użycia (analiza 2026-12-08)

EL = `D:\Komunikator p2p — kopia — kopia\src` (Electron 0.10.1)
RS = `D:\funicular-sandbox\wt-merged-rs` (najpełniejszy workspace Tauri, 7 crate'ów)
Toolchain Rust: portable `D:\funicular-sandbox\rust`, MSVC stable, `scripts\cargo.cmd`.

## Najważniejsze fakty
- Tożsamość: Ed25519 (node:crypto / ed25519-dalek 2), klucz w DPAPI/keyring, vault scrypt/argon2 + AEAD.
- Handshake: podpisany `hello` wiązany z kluczami transportu Noise (anty-relay/replay). Port Rust bajtowo zgodny.
- Sieć: hyperswarm 4 / peeroxide 1.8.3 (Rust, zgodny z Hyperswarm), protomux, UPnP opcjonalnie.
- Transfer plików: SHA-256, blok weryfikacji 1 MiB stały (bez CDC), wire chunk 64 KiB, resume `.part`+bitfield,
  kredyty 8–64 MiB. Wieloźródłowy `fileSwarm.js` (rarest-first, 4 w locie/peer) — NIE przeniesiony do Rust.
- Brak: magazynu bloków adresowanych treścią, deduplikacji, drzew Merkle, commitów, cache skanera.
- `knownPaths.js` to allowlista bezpieczeństwa (nie mapowanie). Mapowania ścieżek brak — piszemy nowe.

## Reuse jak jest
- `EL\shared\pathGuard.js` + `RS\crates\funicular-shared\src\path_guard.rs`
- `EL\shared\folderPathSanitize.js`, `fileMagic.js` + `RS\...\funicular-shared\src\folder.rs`
- `EL\main\files\winLongPath.js`
- `EL\shared\blockBitfield.js` + `RS\crates\funicular-blockmap`
- `identity\keys.js`, `vault.js` + `funicular-shared\src\identity.rs`, `funicular-store\src\{vault,encrypted,disk}.rs`
- `network\framing.js`, `roomTopic.js`, `inviteCode.js`, `muxUpgrade.js`, `upnp*.js`, `interfaceWatch.js`
- `RS\crates\funicular-net\src\{node,peer,session,handshake,framing,topic,invite}.rs`

## Do adaptacji
- handshake (usunąć pola czatu), fileChannelProtocol/file_transfer.rs (adresowanie hashem bloku),
  fileSwarm.js (port do Rust, adresowanie blokiem), blockMap (BLAKE3, zmienny rozmiar),
  folderScan (cache mtime/size, równoległość, ignore, CDC), folderBundle (manifest),
  signalPolicy, peerRegistry, contacts → ACL repo, IPC shim (`prepare-frontend.cjs`).

## Nie używać
Czat, grupy, obecność, media, muzyka, overlay, zdalny dostęp, motywy, i18n 18 języków,
relay HTTP skrzynki, funicular-wasm, stary plan sidecar Node z TAURI_PLAN.md.

## Tryb wspólnego kodowania (co-coding) — analiza
Tylko w Electron (`src\renderer\js\apps\code\codeSession.js`, `src\main\apps\codeProjects.js`,
`src\shared\codeCrdt.js`, `codeSyncProtocol.js`); w Rust tylko lokalne IPC plików (`funicular-app\src\code.rs`).
- **CRDT RGA** (`codeCrdt.js` 23–189): zbieżne scalanie edycji na żywo. Dla VCS: merge historii
  robimy 3-way diff (np. crate `diffy`/`similar`); RGA → ewentualny przyszły tryb edycji na żywo
  (wymaga GC tombstone'ów i indeksu zamiast skanu O(n)).
- **Mapowanie projektu na urządzenie**: rootId = sha256(ścieżka)[:16] + rejestr `projects.json`;
  peery widzą tylko id i nazwę projektu, nigdy ścieżek → ta sama zasada co korzenie w pathmap.
- Skan folderu z ignorowaniem i limitami, zapis atomowy tmp+rename, manifest hashy + diff, kopie
  zapasowe przed nadpisaniem (`codeProjects.js` 17–20, 75–137, 145–200).
- Sprawdzenie symlinków przez kanonikalizację: `code.rs` 76–88 (lepsze niż leksykalne w Electron).
- Braki: brak watchera plików (użyć crate `notify`), brak roli tylko-odczyt, brak historii.

## Zasady z Funicular warte przejęcia
Testy z ukrytym oknem i tymczasowym profilem, osobny cargo target dir na worktree,
wektory testowe JS↔Rust, komentarze po angielsku, commit lokalnie bez pushowania.
