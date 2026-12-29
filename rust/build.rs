use std::{env, fs, io::BufReader, path::PathBuf};

fn main() {
    const RES: &str = "../LowgiUI/Resources";
    println!("cargo:rerun-if-changed={RES}");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    // Precompute 32px premultiplied BGRA layers so the tray needs no image decoder.
    for entry in fs::read_dir(RES).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|x| x != "png") {
            continue;
        }
        let decoder = png::Decoder::new(BufReader::new(fs::File::open(&path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut data = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut data).unwrap();
        assert_eq!(
            (info.width, info.height, info.bit_depth),
            (512, 512, png::BitDepth::Eight)
        );
        let stride = info.color_type.samples();
        let mut pixels = vec![[0u32; 4]; 32 * 32];
        for (i, p) in data.chunks_exact(stride).enumerate() {
            let [r, g, b, a] = match *p {
                [g, a] => [g, g, g, a],
                [r, g, b, a] => [r, g, b, a],
                _ => panic!("unexpected resource format"),
            };
            let dst = &mut pixels[(i / 512 / 16) * 32 + i % 512 / 16];
            for (d, c) in dst.iter_mut().zip([b, g, r, 255]) {
                *d += u32::from(c) * u32::from(a);
            }
        }
        let bytes: Vec<_> = pixels
            .into_iter()
            .flatten()
            .map(|n| ((n + 32640) / 65280) as u8)
            .collect();
        fs::write(
            out.join(path.file_stem().unwrap()).with_extension("bgra"),
            bytes,
        )
        .unwrap();
    }
    winresource::WindowsResource::new()
        .set_icon("../LowgiUI/Resources/logo_black.ico")
        .set("ProductName", "Lowgi")
        .set("CompanyName", "RygTech")
        .set("FileDescription", "Lowgi • Logitech battery monitor")
        .compile()
        .unwrap();
}
