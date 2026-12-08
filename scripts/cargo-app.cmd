@echo off
rem Like cargo.cmd, but with a separate target dir so the app build does not block other cargo runs.
rem cargo with the portable toolchain in D:\funicular-sandbox\rust and the MSVC environment.
rem Example: scripts\cargo.cmd test --workspace --offline
call "H:\VisualStudio\2022\Community\VC\Auxiliary\Build\vcvars64.bat" >nul 2>nul || exit /b 1
set CARGO_HOME=D:\funicular-sandbox\rust\cargo
set RUSTUP_HOME=D:\funicular-sandbox\rust\rustup
set CARGO_TARGET_DIR=D:\funicular-sandbox\p2pvc-app-target
set PATH=%CARGO_HOME%\bin;%PATH%
cargo %*
