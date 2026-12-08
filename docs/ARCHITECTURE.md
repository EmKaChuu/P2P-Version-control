# P2P Version Control — architektura (szkic v0.1, 2026-12-08)

Status: szkic oparty na rekomendowanych odpowiedziach z kwestionariusza
(1A 2C 3C 4C 5C 6D 7B 8D 9A 10D). Zostanie poprawiony po odpowiedziach użytkownika.

## Decyzje użytkownika (2026-12-08) — WIĄŻĄCE, mają pierwszeństwo przed resztą dokumentu
1. Narzędzie ogólne, bez specjalizacji pod typ projektu.
2. Snapshoty + gałęzie, bez automatycznego scalania binarek (konflikt = wybór wersji).
3. Blokady dla binarek + automatyczny merge plików tekstowych.
4. Mapowanie korzeni + wyszukiwanie brakujących plików po nazwie/hashu.
5. Poprawianie ścieżek w plikach tekstowych ORAZ popularnych binarnych od razu (handlery formatów w rdzeniu, nie dopiero wtyczki).
6. P2P + opcjonalny węzeł seed + relay przy trudnym NAT.
7. Role: właściciel / zapis / tylko odczyt.
8. Ilość lokalnej historii konfigurowalna per urządzenie.
9. **Tylko Rust (Tauri). Nigdy Electron.** Crate `p2pvc-node` i katalog `electron/` odpadają.
10. UI w stylu i z motywami Funicular + integracja z Eksploratorem Windows (ikony statusu, menu kontekstowe).

## 1. Cel
Kontrola wersji dużych projektów (gry, 3D, media; GB–TB) przez sieć P2P, bez
centralnego serwera. Kluczowa funkcja: automatyczne przepisywanie ścieżek w
plikach projektu na lokalizacje obowiązujące na danym urządzeniu.

## 2. Warstwy

```
┌──────────────── UI ────────────────┐
│  Tauri (Rust)     │  Electron (JS) │   ten sam frontend HTML/JS
│  invoke('ipc')    │  preload API   │   (shim jak w Funicular)
└─────────┬─────────┴───────┬────────┘
          │                 │ napi-rs (moduł natywny)
┌─────────▼─────────────────▼────────┐
│        p2pvc-core (Rust)           │
│  vcs · chunkstore · pathmap · net  │
└────────────────────────────────────┘
```

Jedna logika w Rust (cargo workspace). Tauri wywołuje ją bezpośrednio,
Electron przez moduł `p2pvc-node` (napi-rs). Frontend jest wspólny.

## 3. Crate'y (cargo workspace `crates/`)

| crate | rola | źródło w Funicular |
|---|---|---|
| `p2pvc-shared` | ścieżki, sanityzacja, path_guard, long path | `funicular-shared` (path_guard.rs, folder.rs) |
| `p2pvc-chunkstore` | magazyn bloków adresowanych treścią (BLAKE3, FastCDC), pakowanie, GC | nowy; idea `.part`+bitfield z `funicular-blockmap` |
| `p2pvc-vcs` | drzewa Merkle, commity (DAG), gałęzie, refy, blokady, statusy, skaner z cache mtime/size | nowy; manifest z `folderBundle` |
| `p2pvc-pathmap` | mapowanie ścieżek i przepisywanie plików (sekcja 6) | nowy |
| `p2pvc-net` | tożsamość Ed25519, handshake, topic, swarm (peeroxide), protokół `want/have/get` bloków, wieloźródłowe pobieranie | `funicular-net` (node, peer, session, handshake, framing, topic, invite) + port `fileSwarm.js` |
| `p2pvc-store` | klucze w keyring, vault, zaszyfrowana konfiguracja | `funicular-store` (vault, disk, encrypted) |
| `p2pvc-app` | aplikacja Tauri 2 | szablon `funicular-app` |
| `p2pvc-node` | binding napi-rs dla Electron | nowy |

Plus `electron/` (main + preload, cienka warstwa nad `p2pvc-node`) i `frontend/`.

## 4. Model danych
- **Blok (chunk)**: FastCDC, średnio 1 MiB (min 256 KiB, max 4 MiB), id = BLAKE3.
  Małe pliki (< 256 KiB) to pojedynczy blok. Deduplikacja między plikami i wersjami.
- **Plik (blob)**: lista id bloków + rozmiar + hash całości.
- **Drzewo (tree)**: posortowane wpisy `{nazwa, typ, tryb, id}`; id = BLAKE3 serializacji.
- **Commit**: `{tree, parents[], autor (klucz), czas, opis}` podpisany Ed25519.
- **Refy**: gałęzie `refs/heads/*`; aktualizacja podpisana, ostatni-wygrywa z
  wykryciem rozbieżności (fork = konflikt do rozwiązania w UI).
- **Blokady**: `locks/<ścieżka>` = {posiadacz, czas, podpis}; rozgłaszane w sieci,
  wymuszane dla typów binarnych z `.p2pvcattributes`.
- Format obiektów: CBOR + nagłówek wersji; obiekty w `.p2pvc/objects/` (pakowane).

## 5. Sieć
- Tożsamość urządzenia/użytkownika: Ed25519 (jak Funicular), klucz w keyring.
- Repozytorium = topic `BLAKE3("p2pvc/repo" + repoId)`; repoId = hash klucza założyciela + losowe.
- Handshake Funicular (podpis wiązany z kluczami Noise) bez pól czatu; dopuszczenie
  tylko członków z listy ACL repozytorium (role: właściciel / zapis / odczyt).
- Protokół (protomux kanał `p2pvc/sync/1`): `refs`, `want-objects`, `have(bitmapa)`,
  `get(chunk ids)`, `blk`, `lock`, `unlock`. Rarest-first i 4 żądania w locie na
  peera (algorytm z `fileSwarm.js`), kontrola przepływu kredytami.
- Węzeł „seed” (zawsze włączony PC/NAS) to zwykły peer z pełną historią, tryb headless (CLI).
- Fallback przy trudnym NAT: relay (do ustalenia po etapie 3).

## 6. Mapowanie ścieżek (pathmap) — funkcja kluczowa
1. **Korzenie (roots)**: repozytorium deklaruje tokeny w pliku `.p2pvcroots.toml` w korzeniu repo
   (obok `.p2pvcignore` i `.p2pvcattributes`; plik zwykły, wersjonowany, więc deklaracje docierają na inne
   urządzenia; np. `PROJECT`, `ASSETS`, `ENGINE`). Każde urządzenie ma lokalną, nie wersjonowaną tabelę
   `token → ścieżka` w `.p2pvc/local/roots.toml` (np. `ASSETS = D:\Biblioteka`). Dawny `.p2pvc/roots.toml`
   jest nadal czytany (migracja); `p2pvc roots set` dopisuje brakujący token do `.p2pvcroots.toml`.
2. **Postać kanoniczna w repo**: przy commicie ścieżki absolutne w plikach
   tekstowych pasujące do lokalnego korzenia są zamieniane na `{ASSETS}/...`
   (separator `/`). Plik w repo jest więc niezależny od urządzenia.
3. **Checkout**: tokeny są rozwijane do lokalnych ścieżek w formacie, jakiego
   oczekuje plik (separator, escapowanie JSON `\\`, cudzysłowy XML, URL-encoding).
4. **Brakujące pliki**: gdy rozwinięta ścieżka nie istnieje, indeks (nazwa +
   rozmiar + BLAKE3) lokalnych katalogów wskazanych przez użytkownika proponuje
   kandydatów; pewne trafienia (zgodny hash) naprawiane automatycznie, reszta w raporcie.
5. **Bezpieczeństwo**: każda zmiana pliku jest odwracalna (hash przed/po zapisany
   w dzienniku), status nie pokazuje przepisanych ścieżek jako zmian użytkownika
   (porównanie na postaci kanonicznej).
6. **Formaty**: rdzeń dla plików tekstowych (wykrycie kodowania, UTF-8/16), reguły w
   `.p2pvcattributes` (glob → handler). Handlery binarne (.blend, .uasset…) jako
   wtyczki w późniejszym etapie.

### 6a. Uniwersalne wykrywanie zależności (wymóg użytkownika: uniwersalnie, nie pod jeden typ projektu)
- Skaner przechodzi wszystkie pliki tekstowe i ciągi znaków w binarnych, szuka:
  ścieżek absolutnych (`X:\`, `X:/`, `X:\\` w JSON, `file:///X:/`, UNC), ścieżek względnych
  pasujących do istniejących plików repo oraz zmiennych typu `%~dp0`.
- Wzorzec dysku musi mieć granicę słowa: `(?<![A-Za-z0-9])[A-Za-z]:[\\/]`, inaczej `https://`
  daje fałszywe `s:/` (sprawdzone na przykładowym serwerze).
- Przepisywane są TYLKO ścieżki wewnątrz zadeklarowanych korzeni (repo + korzenie zewnętrzne).
  Ścieżki obce (np. `C:\buildbot\...` wkompilowane w .exe/.dll) są ignorowane.
- Automatyczna propozycja korzeni: przy pierwszym commicie skaner grupuje znalezione ścieżki
  absolutne po wspólnych prefiksach i proponuje tokeny (np. `D:\redm-server` = `{PROJECT}`,
  `D:\Biblioteka` = `{ASSETS}`); użytkownik zatwierdza w UI/CLI.
- Binarki: zamiana tylko gdy format na to pozwala (handler zna długości/offsety) albo nowa
  ścieżka mieści się w tej samej długości bajtów; w przeciwnym razie raport, nigdy cicha korupcja.
- Przykład testowy (tylko korpus, nie specjalizacja): `D:\redm-server` (u współpracowniczki `E:\...`):
  `mariadb\data\my.ini` (`datadir=D:/redm-server/...`), `txData\default\config.json`,
  `.bat` z `%~dp0` (już przenośne — nie ruszać), `server.cfg` ścieżki względne.

## 7. Przechowywanie lokalne
Konfigurowalne per urządzenie: pełna historia, częściowy klon (obiekty na
żądanie), albo ostatnie N wersji. Węzeł seed zawsze pełny.

## 8. UI
Prosty interfejs narzędziowy: drzewo plików ze statusem, historia, porównanie,
blokady, mapowanie korzeni, lista peerów. Później integracja z Eksploratorem
(ikony nakładki, menu kontekstowe).

### 8a. Wymagania UI od użytkownika (2026-12-08)
- Po dołączeniu do repozytorium w sieci P2P: kreator „wskaż folder” — wybór lokalnego folderu
  projektu (pusty → pełne pobranie; istniejący → dopasowanie/porównanie z repo), potem
  ustawienie lokalnych korzeni (propozycje z `roots suggest`, brakujące tokeny podświetlone).
- Zaufani znajomi w UI: dodawanie po kodzie zaproszenia / ID (Ed25519) z weryfikacją
  odcisku klucza, lista znajomych z obecnością online, nadawanie ról w repozytoriach
  (wzorowane na kontaktach i zaproszeniach Funicular: `contacts.js`, `inviteCode.js`).

## 9. Etapy
1. **Szkielet**: workspace, `p2pvc-shared` (port path_guard/sanitize), CI testów, CLI `p2pvc`.
2. **Chunkstore + VCS lokalnie**: init, add/commit, log, checkout, status ze skanerem z cache. CLI.
3. **Pathmap**: roots, kanonizacja/rozwijanie, indeks brakujących plików, testy na korpusie przykładów.
4. **Sieć**: port tożsamości/handshake/swarm, sync refów i bloków między dwoma węzłami (test two_nodes).
5. **Blokady, ACL, role, zaproszenia.**
6. **Tauri UI** na rdzeniu.
7. **Electron** przez napi-rs, ten sam frontend.
8. Częściowe klony, seed headless, relay, integracja z Eksploratorem, wtyczki binarne.

## 10. Ryzyka
- `peeroxide` (Rust Hyperswarm) to największe ryzyko dostaw/utrzymania; w Funicular
  działa i ma testy interop, ale trzeba sprawdzić dojrzałość.
- Przepisywanie ścieżek w plikach binarnych bywa niemożliwe bez wiedzy o formacie.
- Wydajność skanowania TB: cache mtime/size + równoległy BLAKE3 + watcher systemu plików.
