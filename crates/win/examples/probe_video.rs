//! Lee un vídeo con `win::video` e informa de lo que sale: `cargo run -p midulive-win --example probe_video -- archivo.mp4`.
fn main() {
    let path = std::env::args().nth(1).expect("ruta del vídeo");
    let mut reader = win::video::VideoReader::open(&path).expect("abrir");
    println!("vídeo={} audio={} tamaño={:?}", reader.has_video(), reader.has_audio(), reader.size());
    let started = std::time::Instant::now();
    let mut frames = 0;
    let mut last = 0;
    while let Some(frame) = reader.next_video().expect("imagen") {
        if frames < 3 {
            let px = &frame.pixels[(frame.pixels.len() / 2) & !3..][..4];
            println!("fotograma t={:.3}s {}x{} centro={px:?}", frame.time as f64 / 1e7, frame.width, frame.height);
        }
        frames += 1;
        last = frame.time;
        if frames >= 120 {
            break;
        }
    }
    println!("{frames} fotogramas hasta {:.2}s en {:?}", last as f64 / 1e7, started.elapsed());
    let mut chunks = 0;
    while let Some(chunk) = reader.next_audio().expect("audio") {
        if chunks == 0 {
            println!("audio t={:.3}s {} canales {} Hz {} muestras", chunk.time as f64 / 1e7, chunk.channels, chunk.rate, chunk.samples.len());
        }
        chunks += 1;
        if chunks >= 50 {
            break;
        }
    }
    println!("{chunks} tramos de audio");
}
