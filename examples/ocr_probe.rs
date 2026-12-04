use clipshot::{ocr, paths::Paths};

fn main() -> anyhow::Result<()> {
    let image_path = std::env::args()
        .nth(1)
        .expect("usage: cargo run --no-default-features --example ocr_probe -- IMAGE");
    let bytes = std::fs::read(&image_path)?;
    let paths = Paths::from_env()?;

    let started = std::time::Instant::now();
    let first = ocr::recognize(&paths, &bytes)?;
    eprintln!("first OCR (includes model load): {:?}", started.elapsed());

    let started = std::time::Instant::now();
    let warm = ocr::recognize(&paths, &bytes)?;
    eprintln!("warm OCR: {:?}", started.elapsed());
    eprintln!("same output: {}", first == warm);

    println!("{warm}");
    Ok(())
}
