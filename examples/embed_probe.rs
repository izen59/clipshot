use clipshot::{infer::Infer, paths::Paths};

fn main() -> anyhow::Result<()> {
    let paths = Paths::from_env()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let infer = Infer::new(paths);

    runtime.block_on(async {
        let started = std::time::Instant::now();
        let doc = infer
            .embed_document("Error: listen EADDRINUSE: port 8080 already in use")
            .await?;
        eprintln!("document embed: {:?}, dim={}", started.elapsed(), doc.len());

        let started = std::time::Instant::now();
        let query = infer.embed_query("port already in use").await?;
        eprintln!("query embed: {:?}, dim={}", started.elapsed(), query.len());

        let norm = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
        let dot: f32 = doc.iter().zip(&query).map(|(a, b)| a * b).sum();
        println!(
            "norms doc={:.6} query={:.6} cosine={dot:.6}",
            norm(&doc),
            norm(&query)
        );

        if let Some(path) = std::env::args().nth(1) {
            let bytes = std::fs::read(&path)?;
            let started = std::time::Instant::now();
            let mime = if path.ends_with(".jpg") || path.ends_with(".jpeg") {
                "image/jpeg"
            } else {
                "image/png"
            };
            let image = infer.embed_image(&bytes, mime).await?;
            let dot: f32 = image.iter().zip(&query).map(|(a, b)| a * b).sum();
            println!(
                "image embed: {:?}, dim={}, norm={:.6}, cosine_with_query={dot:.6}",
                started.elapsed(),
                image.len(),
                norm(&image)
            );
        }

        infer.stop().await;
        Ok(())
    })
}
