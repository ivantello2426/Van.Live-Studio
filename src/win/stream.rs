// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Emisión por RTMP o grabación en MP4: H.264 por software (OpenH264) y AAC de
//! Media Foundation. Cada sesión codifica por su cuenta.

use super::audio::{Mix, Mixer};
use super::capture::{Latest, Preview};
use crate::engine::flv::{self, MediaPacket, StreamInfo};
use crate::engine::recorder::Mp4File;
use crate::engine::rtmp::RtmpClient;
use anyhow::{Context as _, Result, bail};
use openh264::OpenH264API;
use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, RateControlMode, SpsPpsStrategy, VuiConfig,
};
use openh264::formats::{BgraSliceU8, YUVBuffer};
use win::aac::{AacEncoder, FRAME_SAMPLES};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const FPS: u32 = 30;
const VIDEO_KBPS: u32 = 4500;
const AUDIO_KBPS: u32 = 160;
/// Margen para que los dispositivos entreguen el audio antes de mezclarlo.
const AUDIO_DELAY_MS: u64 = 100;

/// Reintentos seguidos antes de rendirse al caerse un directo.
const MAX_RECONNECTS: u32 = 10;
/// Primera espera antes de reconectar; se duplica hasta `MAX_RETRY_DELAY`.
const RETRY_DELAY: Duration = if cfg!(test) { Duration::from_millis(100) } else { Duration::from_secs(2) };
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);
/// Una conexión que dura esto se considera buena y reinicia la cuenta.
const STABLE_AFTER: Duration = Duration::from_secs(30);

pub struct Audio {
    pub mix: Arc<Mix>,
    /// Las pruebas no abren dispositivos: emiten silencio.
    pub devices: bool,
}

/// Instante en milisegundos del cuadro AAC número rame.
fn audio_ms(frame: u64) -> u64 {
    frame * FRAME_SAMPLES as u64 * 1000 / 48_000
}

pub enum Event {
    /// En marcha; con los avisos de las fuentes de audio que no abrieron y, al
    /// grabar, el archivo.
    Live(Vec<String>, Option<PathBuf>),
    /// Se cayó el directo (con el motivo) y se está volviendo a conectar.
    Reconnecting(String),
    /// La emisión terminó sola, con el motivo.
    Failed(String),
}

/// Adónde va una sesión.
pub enum Target {
    Rtmp { server: String, key: String },
    /// Carpeta donde crear el MP4.
    File(PathBuf),
}

enum Sink {
    Rtmp(Box<RtmpClient>),
    File(Box<Mp4File>),
}

impl Sink {
    fn open(target: &Target, info: &StreamInfo) -> Result<Self> {
        Ok(match target {
            Target::Rtmp { server, key } => {
                let mut client = RtmpClient::connect(server, key, false)?;
                client.queue_media(&flv::metadata_packet(info));
                Self::Rtmp(Box::new(client))
            }
            Target::File(dir) => Self::File(Box::new(Mp4File::create(dir, info).context("No se pudo crear el archivo")?)),
        })
    }

    fn push(&mut self, packet: &MediaPacket) -> Result<()> {
        match self {
            Self::Rtmp(client) => {
                client.queue_media(packet);
            }
            Self::File(file) => file.push(packet).context("No se pudo escribir la grabación")?,
        }
        Ok(())
    }

    /// Envía lo acumulado.
    fn flush(&mut self) -> Result<()> {
        if let Self::Rtmp(client) = self {
            client.flush_pending().context("Se cortó la conexión")?;
            client.poll_incoming()?;
        }
        Ok(())
    }

    fn close(self) -> Result<()> {
        match self {
            Self::Rtmp(client) => client.close(),
            Self::File(file) => file.finish().context("No se pudo cerrar la grabación")?,
        }
        Ok(())
    }
}

/// Una sesión en marcha en su propio hilo; se detiene al soltarla.
pub struct Stream {
    stop: Arc<AtomicBool>,
    /// Sólo al grabar: hay que esperar a que se cierre el MP4. Una conexión de
    /// red puede tardar y se deja terminar sola.
    recording: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if self.recording.take().is_some_and(|worker| worker.join().is_err()) {
            eprintln!("El hilo de grabación terminó inesperadamente");
        }
    }
}

impl Stream {
    pub fn start(target: Target, latest: Latest, audio: Audio) -> (Self, async_channel::Receiver<Event>) {
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = async_channel::unbounded();
        let flag = stop.clone();
        let to_file = matches!(target, Target::File(_));
        let worker = std::thread::spawn(move || {
            if let Err(error) = run(&target, &latest, &audio, &flag, &sender) {
                eprintln!("{error:#}");
                // Si ya nadie escucha, basta con el aviso anterior.
                let _ = sender.send_blocking(Event::Failed(format!("{error:#}")));
            }
        });
        (Self { stop, recording: to_file.then_some(worker) }, receiver)
    }
}

/// Mantiene la sesión: un directo que ya había empezado se reconecta si falla.
/// Un fallo al conectar la primera vez (clave o servidor mal) se informa ya.
fn run(
    target: &Target,
    latest: &Latest,
    audio: &Audio,
    stop: &AtomicBool,
    events: &async_channel::Sender<Event>,
) -> Result<()> {
    let (mut was_live, mut attempts) = (false, 0);
    loop {
        let (started, mut live) = (Instant::now(), false);
        let Err(error) = session(target, latest, audio, stop, events, &mut live) else { return Ok(()) };
        if live && started.elapsed() >= STABLE_AFTER {
            attempts = 0;
        }
        was_live |= live;
        if matches!(target, Target::File(_)) || !was_live || attempts == MAX_RECONNECTS {
            return Err(error);
        }
        let _ = events.send_blocking(Event::Reconnecting(format!("{error:#}")));
        let until = Instant::now() + (RETRY_DELAY * 2u32.pow(attempts)).min(MAX_RETRY_DELAY);
        attempts += 1;
        while Instant::now() < until {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Una conexión (o un archivo) de principio a fin.
fn session(
    target: &Target,
    latest: &Latest,
    audio: &Audio,
    stop: &AtomicBool,
    events: &async_channel::Sender<Event>,
    live: &mut bool,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let first = loop {
        if let Some(frame) = latest.lock().clone() {
            break frame;
        }
        if Instant::now() > deadline {
            bail!("No llega imagen de la captura");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let size = (first.width, first.height);
    let mut encoder = H264::new()?;
    let mut aac = AacEncoder::new().context("No se pudo crear el codificador AAC")?;
    let mut sink = Sink::open(
        target,
        &StreamInfo {
            width: size.0,
            height: size.1,
            fps: FPS,
            video_kbps: VIDEO_KBPS,
            audio_kbps: AUDIO_KBPS,
            hevc: false,
        },
    )?;
    *live = true;
    let result = pump(&mut sink, size, &mut encoder, &mut aac, latest, audio, stop, events);
    // Una grabación se cierra bien aunque la sesión acabe con un error.
    let closed = sink.close();
    result.and(closed)
}

#[allow(clippy::too_many_arguments)]
fn pump(
    sink: &mut Sink,
    size: (u32, u32),
    encoder: &mut H264,
    aac: &mut AacEncoder,
    latest: &Latest,
    audio: &Audio,
    stop: &AtomicBool,
    events: &async_channel::Sender<Event>,
) -> Result<()> {
    sink.push(&flv::audio_sequence_header())?;
    let (mixer, warnings) = if audio.devices { Mixer::open() } else { (Mixer::default(), Vec::new()) };
    let path = match sink {
        Sink::File(file) => Some(file.path.clone()),
        Sink::Rtmp(_) => None,
    };
    let _ = events.send_blocking(Event::Live(warnings, path));
    mixer.clear();
    let start = Instant::now();
    let (mut tick, mut mixed, mut sent) = (0u64, 0u64, 0u64);
    let mut pcm = [0i16; FRAME_SAMPLES * 2];
    while !stop.load(Ordering::Relaxed) {
        let Some(frame) = latest.lock().clone() else { bail!("La captura se detuvo") };
        if (frame.width, frame.height) != size {
            bail!("El tamaño de la pantalla cambió; vuelve a transmitir");
        }
        let now = start.elapsed().as_millis() as u32;
        // El audio avanza en bloques de 1024 muestras detrás del vídeo.
        while audio_ms(mixed) + AUDIO_DELAY_MS <= u64::from(now) {
            mixer.mix(&audio.mix, &mut pcm);
            mixed += 1;
            for packet in aac.encode(&pcm).context("Falló el audio")? {
                sink.push(&flv::audio_frame_track(&packet, audio_ms(sent) as u32, 0))?;
                sent += 1;
            }
        }
        for packet in encoder.encode(&frame, now)? {
            sink.push(&packet)?;
        }
        sink.flush()?;

        // Ritmo constante aunque la pantalla no cambie. Si vamos muy atrasados
        // (red o CPU lentas), se saltan cuadros en vez de acumularlos.
        tick += 1;
        let elapsed = start.elapsed();
        let next = Duration::from_micros(tick * 1_000_000 / u64::from(FPS));
        if let Some(wait) = next.checked_sub(elapsed) {
            std::thread::sleep(wait);
        } else {
            tick = (elapsed.as_micros() * u128::from(FPS) / 1_000_000) as u64;
        }
    }
    Ok(())
}

/// Codificador H.264 que entrega paquetes FLV.
struct H264 {
    encoder: Encoder,
    /// Última cabecera (SPS/PPS) enviada.
    config: Vec<u8>,
}

impl H264 {
    fn new() -> Result<Self> {
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(VIDEO_KBPS * 1000))
            .max_frame_rate(FrameRate::from_hz(FPS as f32))
            .rate_control_mode(RateControlMode::Bitrate)
            // Un fotograma clave cada 2 s, como piden las plataformas.
            .intra_frame_period(IntraFramePeriod::from_num_frames(FPS * 2))
            .sps_pps_strategy(SpsPpsStrategy::ConstantId)
            .vui(VuiConfig::bt601());
        let encoder = Encoder::with_api_config(OpenH264API::from_source(), config)
            .context("No se pudo crear el codificador H.264")?;
        Ok(Self { encoder, config: Vec::new() })
    }

    /// Codifica un cuadro: la cabecera si cambió y el vídeo (nada si el control
    /// de tasa decide saltarlo).
    fn encode(&mut self, frame: &Preview, ts_ms: u32) -> Result<Vec<MediaPacket>> {
        let size = (frame.width as usize, frame.height as usize);
        let yuv = YUVBuffer::from_bgra8_source(BgraSliceU8::new(&frame.pixels, size));
        let stream = self.encoder.encode(&yuv).context("Falló la codificación")?;
        let (mut sps, mut pps, mut nalus, mut keyframe) = (None, None, Vec::new(), false);
        for layer in (0..stream.num_layers()).filter_map(|i| stream.layer(i)) {
            for nal in (0..layer.nal_count()).filter_map(|i| layer.nal_unit(i)) {
                let nal = strip_start_code(nal);
                match nal.first().map(|byte| byte & 0x1F) {
                    Some(7) => sps = Some(nal.to_vec()),
                    Some(8) => pps = Some(nal.to_vec()),
                    Some(kind) => {
                        keyframe |= kind == 5;
                        // FLV usa prefijos de longitud en lugar de códigos de inicio.
                        nalus.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                        nalus.extend_from_slice(nal);
                    }
                    None => {}
                }
            }
        }
        let mut packets = Vec::new();
        if let (Some(sps), Some(pps)) = (sps, pps) {
            let config = decoder_config(&sps, &pps)?;
            if config != self.config {
                packets.push(flv::video_sequence_header_track(&config, false, 0));
                self.config = config;
            }
        }
        if !nalus.is_empty() {
            let video = flv::video_frame_track(nalus.len(), keyframe, ts_ms, 0, false, 0, |body| {
                body.extend_from_slice(&nalus);
                true
            });
            packets.push(video.context("Cuadro demasiado grande para FLV")?);
        }
        Ok(packets)
    }
}

fn strip_start_code(nal: &[u8]) -> &[u8] {
    nal.strip_prefix(&[0, 0, 0, 1]).or_else(|| nal.strip_prefix(&[0, 0, 1])).unwrap_or(nal)
}

/// AVCDecoderConfigurationRecord con un SPS y un PPS.
fn decoder_config(sps: &[u8], pps: &[u8]) -> Result<Vec<u8>> {
    if sps.len() < 4 {
        bail!("SPS incompleto");
    }
    let mut config = vec![1, sps[1], sps[2], sps[3], 0xFF, 0xE1];
    config.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    config.extend_from_slice(sps);
    config.push(1);
    config.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    config.extend_from_slice(pps);
    Ok(config)
}

#[cfg(test)]
pub(in crate::win) mod tests {
    use super::*;
    use crate::engine::flv::{Amf, PacketKind};
    use crate::engine::rtmp::{ChunkReader, write_chunks};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    fn reply(socket: &mut TcpStream, values: &[Amf]) {
        let mut body = Vec::new();
        values.iter().for_each(|value| value.encode(&mut body));
        let mut wire = Vec::new();
        write_chunks(&mut wire, 3, 20, 0, 0, &body, 128);
        socket.write_all(&wire).unwrap();
    }

    /// Servidor RTMP mínimo: acepta la publicación y devuelve lo recibido.
    pub(in crate::win) fn fake_server(mut socket: TcpStream, limit: usize) -> Vec<(u8, Vec<u8>)> {
        let mut hello = [0u8; 1537];
        socket.read_exact(&mut hello).unwrap();
        socket.write_all(&[3; 1 + 1536 * 2]).unwrap();
        socket.read_exact(&mut [0u8; 1536]).unwrap();
        let (mut reader, mut media, mut buffer) = (ChunkReader::default(), Vec::new(), [0u8; 4096]);
        while media.len() < limit
            && let Ok(read @ 1..) = socket.read(&mut buffer)
        {
            for message in reader.feed(&buffer[..read]).unwrap() {
                if matches!(message.type_id, 8 | 9 | 18) {
                    media.push((message.type_id, message.payload));
                    continue;
                }
                if message.type_id != 20 {
                    continue;
                }
                let command = crate::engine::flv::amf_decode_all(&message.payload);
                let result = |txn: f64| [Amf::str("_result"), Amf::Number(txn), Amf::Null, Amf::Number(1.0)];
                match command.first().and_then(Amf::as_str) {
                    Some("connect") => reply(&mut socket, &result(1.0)),
                    Some("createStream") => reply(&mut socket, &result(4.0)),
                    Some("publish") => reply(
                        &mut socket,
                        &[
                            Amf::str("onStatus"),
                            Amf::Number(0.0),
                            Amf::Null,
                            Amf::Object(vec![("code".into(), Amf::str("NetStream.Publish.Start"))]),
                        ],
                    ),
                    _ => {}
                }
            }
        }
        media
    }

    fn gray_frame() -> Arc<Preview> {
        let (width, height) = (320, 180);
        Arc::new(Preview { width, height, source: (width, height), pixels: vec![128; (width * height * 4) as usize] })
    }

    #[test]
    fn publishes_decodable_video_and_aac_audio() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("rtmp://127.0.0.1:{}/app", listener.local_addr().unwrap().port());
        let server = std::thread::spawn(move || fake_server(listener.accept().unwrap().0, usize::MAX));
        let latest = Latest::default();
        *latest.lock() = Some(gray_frame());
        let audio = Audio { mix: Default::default(), devices: false };
        let (stream, events) = Stream::start(Target::Rtmp { server: url, key: "clave".into() }, latest, audio);
        assert!(matches!(events.recv_blocking().unwrap(), Event::Live(..)));
        std::thread::sleep(Duration::from_millis(500));
        drop(stream);
        let media = server.join().unwrap();
        assert!(media.iter().filter(|(kind, _)| *kind == PacketKind::Audio.tag_type()).count() > 10);
        let video: Vec<_> = media.iter().filter(|(kind, _)| *kind == PacketKind::Video.tag_type()).collect();
        assert!(video.len() > 5);
        // Cabecera de secuencia y, después, un fotograma clave.
        assert_eq!(video[0].1[..2], [0x17, 0x00]);
        assert_eq!(video[1].1[..2], [0x17, 0x01]);

        // El fotograma clave, de vuelta a Annex B, tiene que poder decodificarse.
        let config = &video[0].1[5..];
        let sps_len = usize::from(u16::from_be_bytes([config[6], config[7]]));
        let pps = &config[8 + sps_len + 3..];
        let mut annex_b = [&[0, 0, 0, 1][..], &config[8..8 + sps_len], &[0, 0, 0, 1], pps].concat();
        let mut rest = &video[1].1[5..];
        while rest.len() > 4 {
            let len = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
            annex_b.extend_from_slice(&[0, 0, 0, 1]);
            annex_b.extend_from_slice(&rest[4..4 + len]);
            rest = &rest[4 + len..];
        }
        let mut decoder = openh264::decoder::Decoder::new().unwrap();
        let mut decoded = decoder.decode(&annex_b).unwrap().map(|image| openh264::formats::YUVSource::dimensions(&image));
        if decoded.is_none() {
            decoded = decoder.flush_remaining().unwrap().first().map(openh264::formats::YUVSource::dimensions);
        }
        assert_eq!(decoded, Some((320, 180)));
    }

    #[test]
    fn reconnects_after_the_server_drops_the_stream() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("rtmp://127.0.0.1:{}/app", listener.local_addr().unwrap().port());
        let server = std::thread::spawn(move || {
            fake_server(listener.accept().unwrap().0, 10);
            fake_server(listener.accept().unwrap().0, usize::MAX)
        });
        let latest = Latest::default();
        *latest.lock() = Some(gray_frame());
        let audio = Audio { mix: Default::default(), devices: false };
        let (stream, events) = Stream::start(Target::Rtmp { server: url, key: "clave".into() }, latest, audio);
        assert!(matches!(events.recv_blocking().unwrap(), Event::Live(..)));
        assert!(matches!(events.recv_blocking().unwrap(), Event::Reconnecting(_)));
        assert!(matches!(events.recv_blocking().unwrap(), Event::Live(..)));
        std::thread::sleep(Duration::from_millis(300));
        drop(stream);
        let media = server.join().unwrap();
        // La conexión nueva vuelve a mandar la cabecera de vídeo y un fotograma clave.
        let video: Vec<_> = media.iter().filter(|(kind, _)| *kind == PacketKind::Video.tag_type()).collect();
        assert_eq!(video[0].1[..2], [0x17, 0x00]);
        assert_eq!(video[1].1[..2], [0x17, 0x01]);
    }

    #[test]
    fn records_a_closed_mp4() {
        let dir = tempfile::tempdir().unwrap();
        let folder = std::env::var_os("MIDULIVE_TEST_DIR").map_or_else(|| dir.path().to_path_buf(), PathBuf::from);
        let latest = Latest::default();
        *latest.lock() = Some(gray_frame());
        let audio = Audio { mix: Default::default(), devices: false };
        let (stream, events) = Stream::start(Target::File(folder), latest, audio);
        let Event::Live(_, Some(path)) = events.recv_blocking().unwrap() else { panic!("no empezó a grabar") };
        std::thread::sleep(Duration::from_millis(1500));
        // Soltarla espera a que se escriba el índice.
        drop(stream);
        let file = std::fs::read(path).unwrap();
        for name in [b"ftyp", b"moov", b"avc1", b"mp4a"] {
            assert!(file.windows(4).any(|window| window == name), "falta {}", String::from_utf8_lossy(name));
        }
    }

    /// `rustls` entra en pánico aquí si no hay un proveedor criptográfico claro.
    #[test]
    fn tls_is_configured_for_rtmps() {
        let _ = crate::engine::rtmp::tls_config();
    }
}
