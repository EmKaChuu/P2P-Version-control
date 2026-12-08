# Otwarte uwagi bezpieczeństwa (do naprawy po etapie 3)

Dane z sieci (etap 4) będą niezaufane, więc te punkty muszą być zamknięte przed synchronizacją P2P.

1. `p2pvc-vcs/src/checkout.rs` — zapis/usuwanie podąża za symlinkami/junction w folderach nadrzędnych — NAPRAWIONE (`ensure_no_links`: symlink_metadata każdego przodka, reparse point na Windows; `remove_tracked` też, przycinanie staje na linku).
   Sprawdzać `symlink_metadata` każdego przodka (odmowa przy linku/reparse point) albo kanonikalizować
   rodzica i wymagać `starts_with(kanoniczny root)`; to samo w `remove_tracked`, przerwać przycinanie na linku.
2. `p2pvc-vcs/src/repo.rs` `flatten_tree` — NAPRAWIONE (`MAX_TREE_ENTRIES` = 5 mln, globalny licznik) — limit głębokości nie ogranicza łącznej liczby wpisów
   (drzewo powielające to samo poddrzewo). Globalny licznik wpisów z limitem (np. kilka mln).
3. `p2pvc-chunkstore` — bomba dekompresyjna zstd — NAPRAWIONE (limit MAX_OBJECT_SIZE 64 MiB, dekodowanie strumieniowe).
4. `p2pvc-cli` `log`/`status`/`paths` — NAPRAWIONE (`escape_ctrl`) — znaki sterujące (ESC, C0/C1) w autorze/opisie commita; escapować przed wypisaniem.
5. `checkout.rs` — rozmiar blobu z metadanych: NAPRAWIONE (suma `chunk.len` musi równać się `blob.size`, długość każdego pobranego chunka sprawdzana, bufor nigdy ponad `MAX_MAPPED_SIZE` — dalej strumieniowo).
6. `rewrite.rs` `expand_str` — bomba rozwijania: NAPRAWIONE (przy wyniku > 2 * `MAX_MAPPED_SIZE` lub > 100 000 tokenów treść zostaje bez zmian).
8. OTWARTE (po etapie 4): `pathmap/src/roots.rs` — jeden nieprawidłowy token w wersjonowanym `.p2pvcroots.toml`
   (od peera) blokuje całe repo; pomijać złe wpisy z ostrzeżeniem.
9. OTWARTE (po etapie 4): `cli` `roots list` — opis/token/ścieżka z `.p2pvcroots.toml` wypisywane bez `escape_ctrl`.
7. `rewrite.rs` `expand_str` — spreparowane tokeny (`{ASSETS}/../../Users/...`): NAPRAWIONE (rozwinięcie tylko dla regularnej reszty i gdy kanonizacja rozwiniętej ścieżki odtwarza dokładnie ten sam token).
