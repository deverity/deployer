@echo off
rem Build de producao do Deployer: interface (ui/dist) + binarios release em target\dist.
rem
rem Uso: build-release.bat [all|win|linux]   (padrao: all)
rem   win    target\dist\deployer-windows-x64.exe   (cargo build --release)
rem   linux  target\dist\deployer-linux-x64         (cargo zigbuild, alvo x86_64-unknown-linux-musl)
rem   all    os dois; sem cargo-zigbuild/zig, gera so o do Windows e avisa
rem
rem Requisitos: Rust (cargo), Node.js 20.19+ (npm). Para o Linux: cargo install cargo-zigbuild e o zig no PATH.
rem Outra versao do Node sem mexer no PATH: set NODE_HOME=C:\caminho\do\node antes de rodar.
setlocal EnableExtensions
cd /d "%~dp0"
if defined NODE_HOME set "PATH=%NODE_HOME%;%PATH%"

set "ALVO=%~1"
if "%ALVO%"=="" set "ALVO=all"
if /i not "%ALVO%"=="all" if /i not "%ALVO%"=="win" if /i not "%ALVO%"=="linux" (
    echo Uso: %~nx0 [all^|win^|linux]
    exit /b 2
)

where cargo >nul 2>&1 || (echo [erro] cargo nao encontrado no PATH. Instale o Rust: https://rustup.rs & exit /b 1)
where node >nul 2>&1 || (echo [erro] node nao encontrado no PATH nem em NODE_HOME. Instale o Node.js 20.19+. & exit /b 1)
where npm >nul 2>&1 || (echo [erro] npm nao encontrado no PATH nem em NODE_HOME. & exit /b 1)
for /f "tokens=1,2 delims=v." %%a in ('node -v') do set /a "NODE_NUM=%%a*100+%%b"
for /f %%v in ('node -v') do echo Node %%v
if %NODE_NUM% LSS 2019 echo [aviso] dependencias da interface pedem Node 20.19+; aponte NODE_HOME para uma versao mais nova.

set "LINUX_TARGET=x86_64-unknown-linux-musl"
set "DIST=target\dist"

rem Confere as ferramentas do Linux antes de gastar tempo compilando.
set "FAZ_LINUX=0"
if /i "%ALVO%"=="win" goto :ui
set "FALTA="
where cargo-zigbuild >nul 2>&1 || set "FALTA=[cargo install cargo-zigbuild]"
where zig >nul 2>&1 || set "FALTA=%FALTA% [zig no PATH: https://ziglang.org/download]"
if not defined FALTA set "FAZ_LINUX=1"
if "%FAZ_LINUX%"=="1" goto :ui
if /i not "%ALVO%"=="linux" goto :sem_linux
echo [erro] para o binario Linux falta: %FALTA%
exit /b 1
:sem_linux
echo [aviso] binario Linux pulado, falta: %FALTA%

:ui
echo.
echo == Interface (ui) ==
pushd ui
call npm ci --no-audit --no-fund || goto :falha_ui
call npm run build || goto :falha_ui
popd
rem A interface ja esta em ui\dist: o build.rs so embute, sem rodar o npm de novo.
set "DEPLOYER_SKIP_UI_BUILD=1"

if not exist "%DIST%" mkdir "%DIST%"

if /i "%ALVO%"=="linux" goto :linux
echo.
echo == Windows x64 ==
cargo build --release || goto :falha
copy /y target\release\deployer.exe "%DIST%\deployer-windows-x64.exe" >nul || goto :falha

:linux
if "%FAZ_LINUX%"=="0" goto :fim
echo.
echo == Linux x64 (musl, estatico) ==
rustup target list --installed | findstr /b /c:"%LINUX_TARGET%" >nul || rustup target add %LINUX_TARGET% || goto :falha
cargo zigbuild --release --target %LINUX_TARGET% || goto :falha
copy /y target\%LINUX_TARGET%\release\deployer "%DIST%\deployer-linux-x64" >nul || goto :falha

:fim
echo.
echo == Pronto: %DIST% ==
if exist "%DIST%\deployer-windows-x64.exe" for %%F in ("%DIST%\deployer-windows-x64.exe") do echo   %%~nxF  %%~zF bytes  %%~tF
if exist "%DIST%\deployer-linux-x64" for %%F in ("%DIST%\deployer-linux-x64") do echo   %%~nxF  %%~zF bytes  %%~tF
exit /b 0

:falha_ui
popd
:falha
echo.
echo [erro] build interrompido.
exit /b 1
