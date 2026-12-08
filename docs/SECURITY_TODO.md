# Otwarte uwagi bezpieczeństwa (do naprawy po etapie 3)

Dane z sieci (etap 4) będą niezaufane, więc te punkty muszą być zamknięte przed synchronizacją P2P.

1. `p2pvc-vcs/src/checkout.rs` — zapis/usuwanie podąża za symlinkami/junction w folderach nadrzędnych.
   Sprawdzać `symlink_metadata` każdego przodka (odmowa przy linku/reparse point) albo kanonikalizować
   rodzica i wymagać `starts_with(kanoniczny root)`; to samo w `remove_tracked`, przerwać przycinanie na linku.
2. `p2pvc-vcs/src/repo.rs` `flatten_tree` — limit głębokości nie ogranicza łącznej liczby wpisów
   (drzewo powielające to samo poddrzewo). Globalny licznik wpisów z limitem (np. kilka mln).
3. `p2pvc-chunkstore` — bomba dekompresyjna zstd — NAPRAWIONE (limit MAX_OBJECT_SIZE 64 MiB, dekodowanie strumieniowe).
4. `p2pvc-cli` `log` — znaki sterujące (ESC, C0/C1) w autorze/opisie commita; escapować przed wypisaniem.
