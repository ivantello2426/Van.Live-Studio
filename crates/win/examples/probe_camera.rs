//! Lista las cámaras y lee fotogramas de una: `cargo run -p midulive-win --example probe_camera [id]`.
fn main() {
    let cameras = win::camera::list();
    println!("{} cámara(s):", cameras.len());
    for c in &cameras {
        println!("  {} -> {}", c.name, c.id);
    }
    let id = std::env::args().nth(1).unwrap_or_default();
    if cameras.is_empty() {
        return;
    }
    let mut reader = win::camera::CameraReader::open(&id, 1920, 30).expect("abrir");
    println!("abierta: {:?} a {:.0} fps", reader.size(), reader.fps());
    let started = std::time::Instant::now();
    let mut frames = 0;
    let mut first = None;
    while frames < 90 {
        let frame = reader.next_frame().expect("fotograma");
        if first.is_none() {
            let px = &frame.pixels[(frame.pixels.len() / 2) & !3..][..4];
            println!("primer fotograma tras {:?}: {}x{} centro={px:?}", started.elapsed(), frame.width, frame.height);
            first = Some(());
        }
        frames += 1;
    }
    println!("{frames} fotogramas en {:?} ({:.1} fps)", started.elapsed(), frames as f64 / started.elapsed().as_secs_f64());
}
