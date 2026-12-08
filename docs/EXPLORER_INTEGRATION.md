# Integracja z Eksploratorem Windows (decyzja 10)

Cel: status plików widoczny w Eksploratorze (ikony nakładek) i szybkie akcje z menu kontekstowego.

## Opcje

### A. Ikony nakładek: `IShellIconOverlayIdentifier` (klasyczny COM)
- Biblioteka DLL (COM in-proc) zarejestrowana w `HKLM\...\ShellIconOverlayIdentifiers`. Eksplorator pyta ją o każdy plik/folder.
- Minusy: wymaga uprawnień administratora (HKLM), **Windows ładuje tylko 15 nakładek** i wpisy sortowane alfabetycznie
  (OneDrive, Dropbox, TortoiseGit już je zajmują - trzeba nazwy z wiodącymi spacjami, co jest znaną sztuczką), DLL ładuje się
  do procesu explorer.exe (awaria = awaria Eksploratora), szybkie odpowiedzi są obowiązkowe (cache statusów w DLL).
- Plusy: działa wszędzie, w dowolnym folderze, bez zmian w modelu plików.

### B. Cloud Files API (`cfapi`, jak OneDrive)
- Folder synchronizacji zarejestrowany jako „sync root"; Windows sam rysuje ikony stanu (chmurka, ptaszek, kółko synchronizacji)
  i obsługuje pliki „na żądanie" (placeholdery).
- Plusy: nowoczesne, bez wstrzykiwania DLL w Eksploratora, bez limitu 15 nakładek, naturalnie pasuje do częściowych klonów
  (etap 8: obiekty na żądanie).
- Minusy: **zmienia semantykę folderu** - pliki stają się placeholderami, a narzędzia (silniki gier, DCC) czytają je przez
  hydratację; sync root nie może być zagnieżdżony, a repozytorium wskazane przez użytkownika (np. istniejący katalog projektu
  z `.git`/`.p2pvc`) trzeba by przenieść. Ryzykowne dla dużych projektów (GB-TB) i dla narzędzi, które skanują dysk.

### C. Menu kontekstowe: `IExplorerCommand` + pakiet sparse (nowe menu Windows 11)
- Komponent COM (może być w Rust przez `windows` crate) zadeklarowany w manifeście pakietu *sparse* (tożsamość pakietu bez
  instalacji całej aplikacji z MSIX). Pojawia się w nowym menu Windows 11, nie tylko w „Pokaż więcej opcji".
- Wymaga podpisanego pakietu (certyfikat zaufany lub Store) - zgodne z kierunkiem dystrybucji przez Microsoft Store.

### D. Menu kontekstowe: wpis w rejestrze (klasyczny, `shell\verb`)
- Klucz `HKCU\Software\Classes\Directory\shell\P2PVC` (+ `Directory\Background\shell`) z poleceniem `app.exe --open "%1"`.
- Tylko HKCU, bez administratora, odwracalne jedną akcją. W Windows 11 trafia do „Pokaż więcej opcji".

## Rekomendacja

1. **Teraz (zaimplementowane):** opcja D. Prosta, bezpieczna, instalowana i usuwana przyciskiem w Ustawieniach
   (`explorer:install` / `explorer:uninstall`, moduł `explorer.rs`, tylko HKCU). Aplikacja startuje z `--open <folder>` i
   pokazuje repozytorium.
2. **Następny krok - ikony statusu: opcja A**, ale jako osobny, minimalny DLL w Rust (`p2pvc-shell`), który nie robi nic
   poza odczytem małego pliku stanu `.p2pvc/shellstatus` (zapisywanego przez aplikację/serve: lista zmienionych ścieżek).
   Dzięki temu DLL w procesie Eksploratora nie skanuje dysku ani nie dotyka sieci. Instalacja wymaga administratora
   (jednorazowo, w instalatorze), a konflikt z limitem 15 nakładek rozwiązujemy nazwą klucza z wiodącą spacją.
3. **Docelowo, razem z pakietem Store:** opcja C (nowe menu Windows 11) w pakiecie sparse; wpis D zostaje jako zapasowy.
4. **Cloud Files API (B)** rozważyć dopiero przy częściowych klonach (etap 8): tam placeholdery mają sens, a ikony stanu
   dostajemy za darmo. Nie dla zwykłych roboczych katalogów projektu.

Uzasadnienie: celem są duże projekty edytowane przez zewnętrzne narzędzia, więc nie wolno zmieniać, jak pliki leżą na dysku
(odrzuca B jako domyślne), a integracja nie może destabilizować Eksploratora (A trzymamy minimalne i tylko do odczytu).
