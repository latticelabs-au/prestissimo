//! Downloads one book's audio files from a real server the way the Audiobooks plugin does, and
//! times it. Prints counts, sizes and timings only: never titles, addresses or tokens.
//!
//! ```text
//! $env:PRESTISSIMO_ABS_SERVER, $env:PRESTISSIMO_ABS_USER, $env:PRESTISSIMO_ABS_PASSWORD = ...
//! .\build.ps1 run --release -p prestissimo-audiobookshelf --example download '--' "<title words>" <folder>
//! ```

use prestissimo_audiobookshelf::Client;
use std::path::PathBuf;
use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let env = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
    let mut args = std::env::args().skip(1);
    let wanted = args.next().expect("give title words").to_lowercase();
    let folder = PathBuf::from(args.next().expect("give a folder"));
    std::fs::create_dir_all(&folder)?;
    let client = Client::sign_in(&env("PRESTISSIMO_ABS_SERVER"), &env("PRESTISSIMO_ABS_USER"), &env("PRESTISSIMO_ABS_PASSWORD"))?;
    let library = client.libraries()?.into_iter().next().expect("no book library");
    let summary = client.books(&library.id)?.into_iter().find(|b| b.title.to_lowercase().contains(&wanted)).expect("no such book");
    let book = client.book(&summary.id)?;
    let total: u64 = book.audio_files.iter().map(|f| f.size).sum();
    println!("{} audio files, {:.1} MB, {:.1} h", book.audio_files.len(), total as f64 / 1e6, book.summary.duration / 3600.0);
    let started = Instant::now();
    for (n, file) in book.audio_files.iter().enumerate() {
        let ext = std::path::Path::new(&file.filename).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_else(|| "m4b".into());
        let dest = folder.join(format!("{n:03}.{ext}"));
        let t = Instant::now();
        let mut last = Instant::now();
        let whole = client.download_file(&summary.id, &file.ino, (file.size > 0).then_some(file.size), &dest, |done, all| {
            if last.elapsed().as_secs_f64() >= 1.0 {
                last = Instant::now();
                println!("  file {n}: {:.1} of {:.1} MB", done as f64 / 1e6, all.unwrap_or(0) as f64 / 1e6);
            }
            true
        })?;
        let got = std::fs::metadata(&dest)?.len();
        println!("file {n}: whole {whole}, {got} bytes (server says {}), {:.2} s", file.size, t.elapsed().as_secs_f64());
        assert_eq!(got, file.size, "the size differs from the server's");
        println!("PATH {}", dest.display());
    }
    let secs = started.elapsed().as_secs_f64();
    println!("downloaded {:.1} MB in {secs:.2} s ({:.1} MB/s)", total as f64 / 1e6, total as f64 / 1e6 / secs);
    client.sign_out()?;
    Ok(())
}
