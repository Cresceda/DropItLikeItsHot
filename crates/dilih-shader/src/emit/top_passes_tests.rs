//! `DILIH_TOP_BOOK=<known-shaders.bin> DILIH_TOP_HASHES=<16 hex>,... DILIH_TOP_OUT=<dir outside
//! the repository>`: the book's programs of those hashes, translated as for a host of 32-lane
//! waves (an NVIDIA card), written as `.dxil` with their native code as `.gcn.txt` (offline
//! study of the costliest passes; game-derived, so nothing of it is kept in the tree).
//! `DILIH_EXCHANGE_PAIRS` and `DILIH_EXCHANGE_ALTERNATE` are taken from the environment too.

#[test]
#[ignore]
fn dump_programs_by_hash() {
    let (Some(book), Ok(hashes), Some(out)) = (
        std::env::var_os("DILIH_TOP_BOOK"),
        std::env::var("DILIH_TOP_HASHES"),
        std::env::var_os("DILIH_TOP_OUT"),
    ) else {
        return;
    };
    let out = std::path::PathBuf::from(out);
    assert!(
        !out.starts_with(env!("CARGO_MANIFEST_DIR").trim_end_matches("crates\\dilih-shader")),
        "a dump inside the repository"
    );
    std::fs::create_dir_all(&out).unwrap();
    super::set_host_max_wave(32);
    super::set_host_nvidia(true);
    // (tests read neither switch from the environment)
    let set = |name: &str| std::env::var_os(name).map(|v| v == "1");
    super::lower::exchange2::TEST_ON.set(set("DILIH_EXCHANGE_PAIRS"));
    super::lower::exchange_alt::TEST_ON.set(set("DILIH_EXCHANGE_ALTERNATE"));
    let wanted: Vec<&str> = hashes
        .split(',')
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .collect();
    for (stage, hash, container) in crate::hwrt::tests::book(std::path::Path::new(&book)) {
        let h: String = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
        if !wanted.contains(&h.as_str()) {
            continue;
        }
        let name = super::levers::program_name(&container)
            .unwrap_or("?")
            .to_owned();
        let c = crate::Container::parse(&container).unwrap();
        let dxil = c
            .part(crate::FourCC::DXIL)
            .or(c.part(crate::FourCC::ACCC))
            .unwrap();
        let mut gcn = String::new();
        for n in crate::native_programs(dxil.data).unwrap() {
            let list = crate::gfx10::decode(&n.code).unwrap_or_default();
            gcn += &format!(
                "; {:?} wave64={} {} instructions\n",
                n.stage,
                n.wave64,
                list.len()
            );
            for i in &list {
                gcn += &i.text(n.wave64);
                gcn.push('\n');
            }
        }
        std::fs::write(out.join(format!("{h}.{stage}.gcn.txt")), gcn).unwrap();
        match super::translate(&container) {
            Ok(s) => {
                eprintln!("{h} stage {stage} {name}: {} bytes of DXIL", s.dxil.len());
                std::fs::write(out.join(format!("{h}.{stage}.dxil")), &s.dxil).unwrap();
            }
            Err(e) => eprintln!("{h} stage {stage} {name}: {e}"),
        }
    }
}
