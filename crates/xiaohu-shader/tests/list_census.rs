//! Census, not a check (ignored): per container in `XIAOHU_CENSUS_DIR`, its view-table
//! entry reads by kind (fixed, computed, unaligned), with and without list words in
//! the user data, written to `XIAOHU_CENSUS_OUT`.

#[test]
#[ignore]
fn census() {
    let (Some(dir), Some(out)) = (std::env::var_os("XIAOHU_CENSUS_DIR"), std::env::var_os("XIAOHU_CENSUS_OUT")) else {
        return;
    };
    xiaohu_shader::emit::set_host_nvidia(true);
    xiaohu_shader::emit::set_host_max_wave(32);
    let mut lines = String::new();
    let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    names.sort();
    for p in names {
        let bytes = std::fs::read(&p).unwrap();
        let _ = xiaohu_shader::emit::take_list_reads();
        let r = std::panic::catch_unwind(|| xiaohu_shader::emit::translate(&bytes));
        let [fixed, computed, unaligned] = xiaohu_shader::emit::take_list_reads();
        let lists = match r {
            Ok(Ok(s)) => s.root_srvs.contains(&xiaohu_shader::emit::SLOT_TABLES).to_string(),
            _ => "err".to_owned(),
        };
        lines += &format!("{}\t{fixed}\t{computed}\t{unaligned}\t{lists}\n", p.file_name().unwrap().to_string_lossy());
    }
    std::fs::write(out, lines).unwrap();
}
