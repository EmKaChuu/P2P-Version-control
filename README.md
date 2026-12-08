# P2P Version Control

Kontrola wersji dużych projektów (gry, 3D, media) przez sieć P2P, bez centralnego serwera, z automatycznym
mapowaniem ścieżek w plikach projektu na lokalizacje danego urządzenia. Szczegóły: `docs\ARCHITECTURE.md`.

Status: etap 1 (szkielet). Polecenia CLI są na razie atrapami.

## Układ

- `crates/p2pvc-shared` - walidacja ścieżek (path_guard), sanityzacja ścieżek względnych, `\\?\` dla długich ścieżek
- `crates/p2pvc-cli` - plik wykonywalny `p2pvc` (init, status, commit, log, checkout, roots)
- `crates/p2pvc-chunkstore`, `p2pvc-vcs`, `p2pvc-pathmap`, `p2pvc-net` - puste crate'y na kolejne etapy
- `scripts\cargo.cmd` - cargo z przenośnym toolchainem (`D:\funicular-sandbox\rust`), cel budowania `target\`

## Budowanie i testy

```
scripts\cargo.cmd build --workspace --offline
scripts\cargo.cmd test --workspace --offline
scripts\cargo.cmd clippy --workspace --offline
scripts\cargo.cmd run -p p2pvc-cli --offline -- --version
```