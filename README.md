<p align="center">
  <img src="resources/windows/vanlive.png" width="128" height="128" alt="Icono de Van.Live Studio">
</p>

<h1 align="center">Van.Live Studio</h1>

<p align="center">
  <b>Transmite en vivo a todas partes a la vez, desde Windows y macOS.</b><br>
  Una alternativa nativa a OBS, escrita en Rust.
</p>

<p align="center">
  <i>Based on Midulive by midudev (<a href="https://github.com/midudev/midulive">https://github.com/midudev/midulive</a>)</i>
</p>

> [!NOTE]
> **Van.Live Studio es un fork de [Midulive](https://github.com/midudev/midulive)**, la app creada por
> **[Miguel Ángel Durán (midudev)](https://github.com/midudev)**. Todo el diseño, el motor de
> composición y emisión, la interfaz y casi todo el código son trabajo suyo. Van.Live Studio parte de ahí
> para llevarlo a Windows y añadir algunas funciones. No es la versión oficial de Midulive ni está
> respaldado por su autor: los errores de este fork son nuestros, no suyos.

<p align="center">
  <img src="docs/img/windows-app.png" alt="Van.Live Studio en Windows: escena con una cámara web, mezclador de audio y destinos de emisión" width="900">
</p>

<p align="center">
  <a href="https://github.com/ivantello2426/Van.Live-Studio/releases/latest"><b>⬇ Descargar el instalador para Windows</b></a>
</p>

## Créditos

- **Autor principal:** [Miguel Ángel Durán (midudev)](https://github.com/midudev), creador de
  [Midulive](https://github.com/midudev/midulive). Copyright © 2026 Miguel Ángel Durán.
- **Van.Live Studio (fork):** port a Windows y las mejoras de la lista de abajo.
- Gracias también a [OBS Studio](https://obsproject.com) y a todas las personas que lo han hecho
  posible durante años: Midulive no comparte código con OBS, pero le debe mucho al camino que abrió.

Si te gusta este proyecto, dale una estrella y apoya primero al
[original](https://github.com/midudev/midulive).

## Qué añade Van.Live Studio a Midulive

### Windows
Midulive es una app solo para macOS (Metal, VideoToolbox, ScreenCaptureKit). Van.Live Studio tiene un motor
para Windows con la misma interfaz:

- **Captura** de pantallas y ventanas con Windows Graphics Capture.
- **Audio** del micrófono y del sistema (loopback) con WASAPI, mezclado con el mismo mezclador del
  original.
- **Codificación** H.264 por hardware con Media Foundation (con OpenH264 de respaldo) y AAC con
  Media Foundation.
- **Emisión** RTMP/RTMPS a varios destinos a la vez, con reconexión, y **grabación** en MP4.
- **Lienzo vertical 9:16** junto al horizontal, también en Windows.
- Atajos con `Ctrl` en lugar de `⌘`.

### Funciones nuevas
- **Reproducción de vídeo** (Windows): las fuentes de vídeo se reproducen directamente, con imagen y
  sonido sincronizados, con repetición y silencio, decodificadas con Media Foundation.
- **Modo estudio** (Windows): como en OBS, a la izquierda la *vista previa* que editas y a la derecha
  el *programa* que sale en vivo. El botón **Transición** pasa la vista previa al directo con la
  transición configurada.
- **Escuchar (monitor de audio)** (Windows): oye en tu PC el audio de los vídeos que salen en
  directo, como «Monitorizar y emitir» de OBS. El micrófono y el audio del sistema no se repiten, y se
  avisa si el audio del sistema lo captaría dos veces.
- **Cintillos** (Windows): rótulos con nombre y cargo o cinta de noticias, en 11 diseños animados, con
  12 estilos listos para usar, paleta de colores y tu logo o tu propia imagen de fondo (PNG o JPG).
- **Facebook Live** como destino.

### Correcciones
- Las rutas locales en las fuentes web (`C:\…`, `~/…`) se convierten en `file:///` válidos en
  Windows.
- Twitch Enhanced Broadcasting recibe la memoria real del equipo y el sistema correcto en Windows.
- Las pruebas que suponían un Mac ahora tienen en cuenta cada plataforma.

### Al pasar de Midulive a Van.Live Studio
La primera vez que abres Van.Live Studio se copia tu configuración de Midulive (escenas, fuentes, destinos)
a la carpeta `%APPDATA%\Van.Live`. La de Midulive queda intacta.

## Funciones (heredadas de Midulive)

- **Multistream** a YouTube, Twitch, Kick, Facebook, Instagram, TikTok, X o cualquier servidor RTMP.
  Se codifica una vez y se envía a todos; un destino que se cae se reconecta solo.
- **Horizontal y vertical a la vez**: un segundo lienzo 9:16 con su propia composición.
- **Twitch y YouTube integrados**: inicias sesión y la clave se pone sola. Los dos chats en un panel,
  título y categoría sin salir de la app, Twitch Enhanced Broadcasting.
- **Fuentes**: pantalla, ventana, cámara, micrófono, imágenes, vídeo, texto, cuentas atrás, páginas
  web y el chat en pantalla.
- **Grabación** en MP4 directamente desde la emisión.
- Pensado para **directos largos**: bitrate adaptativo y dispositivos que se recuperan solos.
- En **español e inglés**.

En macOS, Midulive mide un 27 % menos de CPU y un 58 % menos de memoria que OBS Studio con la misma
escena (cifras del proyecto original; ver su [README](https://github.com/midudev/midulive#readme)).

## Estado en Windows

Funciona: escenas y fuentes, captura de pantalla y ventana, cámara, imágenes, texto, cintillos, cuentas
atrás, vídeo, micrófono y audio del sistema, chat en pantalla, multistream, grabación, lienzo vertical, modo
estudio y escucha.

Aún no: fuentes web (se ven como un recuadro con su nombre), quitar el fondo de la cámara y
uso de GPU en el panel de estado.

## Compilar

Necesitas [Rust](https://rustup.rs) y, en Windows, las Visual Studio Build Tools («Desarrollo para
el escritorio con C++»).

```sh
git clone <url-de-este-fork> van-live && cd van-live
cargo run --release
```

El ejecutable es `target/release/vanlive.exe` (o `vanlive` en macOS). En Windows lleva el icono y el
runtime de C incrustados (`.cargo/config.toml`): es un solo `.exe` que funciona sin instalar nada más.

### Instalador de Windows

Con [Inno Setup 6](https://jrsoftware.org/isinfo.php) (`winget install JRSoftware.InnoSetup`):

```powershell
powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1
```

Genera `dist\Van.Live-Studio-Setup-<versión>.exe` (unos 10 MB): asistente en español, accesos directos en
el menú Inicio y, si se elige, en el escritorio, y desinstalador en «Agregar o quitar programas».
Se instala por usuario sin pedir administrador. Al desinstalar se conserva la configuración de
`%APPDATA%\Van.Live`. La definición está en [installer/vanlive.iss](installer/vanlive.iss).

Para iniciar sesión en Twitch o YouTube hacen falta credenciales de una app propia en `.env.local`:
ver [Desarrollo](docs/DEVELOPMENT.md#platform-credentials). Un fork debe registrar **sus propias**
apps de Twitch y YouTube, no usar las de Midulive.

OpenH264 se compila desde el código fuente y no incluye la licencia de patentes de Cisco: revísalo
antes de distribuir binarios.

## Estructura

| Ruta                | Qué hay                                                                   |
| ------------------- | ------------------------------------------------------------------------- |
| `src/`              | La app: motor (captura, composición, audio, codificación), interfaz y configuración |
| `src/engine/win_*`  | Motor de Windows de Van.Live Studio (captura, composición, vídeo, codificación)   |
| `src/brand.rs`      | Nombre de la app, atribución y migración desde Midulive                    |
| `crates/platform/`  | Enlaces seguros a los frameworks de macOS (de Midulive)                    |
| `crates/win/`       | Enlaces seguros a Media Foundation y Windows (de Van.Live Studio)                 |
| `vendor/gpui-pre/`  | Framework de interfaz incluido en el repositorio                           |
| `resources/`        | Logos de plataformas, `Info.plist`, permisos y traducciones                |
| `docs/`             | [Guía de uso](docs/GUIDE.md) y [notas de desarrollo](docs/DEVELOPMENT.md) (de Midulive) |

## Seguridad

¿Encontraste una vulnerabilidad? Sigue la [política de seguridad](SECURITY.md) en lugar de abrir un
issue público.

## Licencia

Van.Live Studio, como Midulive, es software libre bajo la [GNU GPL v3](LICENSE), con los
[términos adicionales](NOTICE.md) de Midulive:

- **Atribución**: todo lo que parta de Midulive debe decir *"Based on Midulive by midudev"* en su
  ventana «Acerca de». Van.Live Studio lo muestra ahí y al principio de este README.
- **Nombre e icono**: «Midulive» y su icono son marcas de Miguel Ángel Durán. Por eso este fork se
  llama Van.Live Studio y no usa el icono de Midulive. Ver [TRADEMARKS.md](TRADEMARKS.md).

Los avisos de terceros están en [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md). Los logos de las
plataformas son marcas de sus dueños.
