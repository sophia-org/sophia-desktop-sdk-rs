//! Linux Session test peer. Read EPOCH SOCKET_PATH FRAMES, then go and exit.
//! With --frames, hold the final image through exit. Otherwise the driver
//! releases the final destination reader after settled.
#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("private ST1 requires Linux");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use sophia_shell_client::private_panel::{FRAME_BYTES, Mode, Panel};
    use std::{
        io::{self, BufRead, Write},
        path::Path,
        time::Duration,
    };
    type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
    fn line() -> Result<String> {
        let mut command = String::new();
        std::io::Read::take(io::stdin().lock(), 256).read_line(&mut command)?;
        command
            .pop()
            .filter(|c| *c == '\n')
            .ok_or("incomplete instruction")?;
        Ok(command)
    }
    fn sync(message: &str, command: &str) -> Result<()> {
        println!("{message}");
        io::stdout().flush()?;
        if line()? != command {
            return Err("wrong command".into());
        }
        Ok(())
    }
    let mut args = std::env::args_os().skip(1);
    let mode = match (args.next(), args.next()) {
        (None, None) => Mode::Transfers,
        (Some(arg), None) if arg == "--frames" => Mode::RetainedPair,
        _ => return Err("expected only optional --frames".into()),
    };
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(60));
        std::process::exit(124);
    });
    let config = line()?;
    let mut fields = config.split(' ');
    let epoch = fields.next().ok_or("epoch")?.parse()?;
    let path = fields.next().ok_or("path")?;
    let frames = fields.next().ok_or("frames")?.parse::<u32>()?;
    if frames == 0 || (mode == Mode::RetainedPair && frames != 2) || fields.next().is_some() {
        return Err("configuration".into());
    }
    let mut panel = Panel::connect_with_mode(Path::new(path), epoch, mode)?;
    sync("ready", "go")?;
    let mut pixels = vec![0; FRAME_BYTES];
    for n in 1..=frames {
        for (i, pixel) in pixels.chunks_exact_mut(4).enumerate() {
            let value = ((u64::from(n) << 32) | i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            pixel.copy_from_slice(&(((value ^ (value >> 29)) as u32) | 0xff00_0000).to_le_bytes());
        }
        panel = panel.draw(&pixels)?;
    }
    if mode == Mode::Transfers {
        println!("settled");
        io::stdout().flush()?;
    }
    let _held = panel.collect()?;
    if mode == Mode::RetainedPair {
        println!("settled");
        io::stdout().flush()?;
    }
    sync("returned", "exit")
}
