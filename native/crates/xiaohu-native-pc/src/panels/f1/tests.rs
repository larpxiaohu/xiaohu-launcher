use super::*;

/// One picture as a PNG file, over a grey that stands for the game.
pub(super) fn png(path: &Path, output: [u32; 2], pane: &crate::panels::Pane) {
    let [w, h] = output;
    let mut rows = Vec::new();
    for y in 0..h {
        rows.push(0u8);
        for x in 0..w {
            let (px, py) = (x.wrapping_sub(pane.at[0]), y.wrapping_sub(pane.at[1]));
            let texel = if px < pane.size[0] && py < pane.size[1] { pane.texels[(py * pane.size[0] + px) as usize] } else { 0 };
            let under = 96 * (255 - (texel >> 24)) / 255;
            rows.extend([16, 8, 0].map(|at| ((texel >> at & 255) + under).min(255) as u8));
        }
    }
    let crc = |bytes: &[u8]| {
        !bytes.iter().fold(!0u32, |c, &b| (0..8).fold(c ^ u32::from(b), |c, _| if c & 1 != 0 { c >> 1 ^ 0xedb8_8320 } else { c >> 1 }))
    };
    let (a, b) = rows.iter().fold((1u32, 0u32), |(a, b), &v| ((a + u32::from(v)) % 65521, (b + (a + u32::from(v)) % 65521) % 65521));
    let mut packed = vec![0x78, 1];
    let last = rows.chunks(65535).count() - 1;
    for (i, part) in rows.chunks(65535).enumerate() {
        packed.push(u8::from(i == last));
        packed.extend((part.len() as u16).to_le_bytes());
        packed.extend((!(part.len() as u16)).to_le_bytes());
        packed.extend(part);
    }
    packed.extend((b << 16 | a).to_be_bytes());
    let mut file = b"\x89PNG\r\n\x1a\n".to_vec();
    let head = [&w.to_be_bytes()[..], &h.to_be_bytes(), &[8, 2, 0, 0, 0]].concat();
    for (kind, data) in [(b"IHDR", head), (b"IDAT", packed), (b"IEND", Vec::new())] {
        let chunk = [&kind[..], &data].concat();
        file.extend((data.len() as u32).to_be_bytes());
        file.extend(&chunk);
        file.extend(crc(&chunk).to_be_bytes());
    }
    std::fs::write(path, file).unwrap();
}

#[test]
fn the_pacing_row_shows_what_the_variable_makes_the_program_do() {
    let row = &extra::STARTS[extra::start("fg_backend").unwrap()];
    let shows = |variable, kept| row.values[extra::shown_of(row, variable, kept)].0;
    assert_eq!(["ngx", "xiaohu-native", "sl", "Streamline"].map(|v| shows(Some(v), 0)), ["xiaohu-native", "xiaohu-native", "streamline", "streamline"]);
    // Whatever else is said there leaves it to the program, also over what is kept.
    assert_eq!(["auto", "x"].map(|v| shows(Some(v), 2)), ["auto", "auto"]);
    assert_eq!([0, 1, 2].map(|kept| shows(None, kept)), ["auto", "xiaohu-native", "streamline"]);
}

/// A virus scanner or OneDrive has the menu's own file for itself while a row is changed: the other rows stay.
#[test]
fn a_menu_file_that_cannot_be_read_is_not_written_over() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let folder = std::env::temp_dir().join(format!("xiaohu-native-menu-held-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("settings.ini");
    let file = menu_path(&path);
    std::fs::write(&file, "console = series-s\nlanguage = de\n").unwrap();
    let mut s = State { file: file::File::parse(""), path: path.clone(), opts: Vec::new(), menu: menu::Menu::default(), live: true };
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&file).unwrap();
    menu::set_value(&mut s, "see", Some("30"));
    assert_eq!(menu::value(&s, "see").as_deref(), Some("30"), "it counts all the same");
    // What is taken out meanwhile stays out, though it stands in the file.
    menu::set_value(&mut s, "language", None);
    drop(held);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "console = series-s\nlanguage = de\n");
    // The next change has all of it.
    menu::set_value(&mut s, "text", Some("large"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "console = series-s\nsee = 30\ntext = large\n");
    // Without a file there is nothing to lose.
    std::fs::remove_file(&file).unwrap();
    assert!(menu_file(&path).unwrap().is_empty());
    std::fs::remove_dir_all(&folder).unwrap();
}

/// What a row is where the menu's file says nothing.
fn by_itself(key: &str) -> &'static str {
    extra::start_rows().into_iter().find(|row| row.key == key).unwrap_or_else(|| panic!("{key}")).default
}

/// "Lighting on two threads" stands behind the recording threads, is for every card, and is by itself what its constant says.
#[test]
fn the_lighting_on_two_threads_is_a_row_for_every_card() {
    let i = extra::start("light_halves").unwrap();
    let row = &extra::STARTS[i];
    assert_eq!((row.first, row.values[0].0, row.values[1].0), (Some(crate::engine::light_halves::SWITCH), "0", "1"));
    assert_eq!(Some(i), extra::start("recording_threads").map(|i| i + 1));
    assert!(extra::from_next_start(row.key) && base::begin::has(row.key) && base::ready::start(row.key));
    assert_eq!(by_itself(row.key) == "1", crate::engine::light_halves::BY_ITSELF);
}

/// What a word from outside for one of the betas that are on by themselves shows as: never On where it is off.
#[test]
fn a_word_from_outside_shows_as_it_counts() {
    let shown = |key: &str, value: &str| extra::shown_of(&extra::STARTS[extra::start(key).unwrap()], Some(value), 1);
    for key in ["more_shaders", "faster_rays", "shorter_waits"] {
        assert_eq!(["0", " off ", "No", "1", "on"].map(|value| shown(key, value)), [0, 0, 0, 1, 1], "{key}");
    }
    assert_eq!(["0", "off", "1", " 2", "3"].map(|value| shown("light_halves", value)), [0, 0, 1, 1, 1]);
}

/// A settings' file or a profile from before 4.2.3 has an Off for the betas that are on by themselves since, whoever chose it: it says nothing against them.
/// One of now does.
#[test]
fn an_old_files_off_says_nothing_against_what_is_on_since() {
    let keys = |text: &str| {
        let lines = share::parse(text).unwrap().into_iter();
        lines.filter(|line| line.section == share::MENU_SECTION).map(|line| line.key).collect::<Vec<_>>()
    };
    let file = |knows: &str| format!("[xiaohu-native-settings]\nversion = 1\n{knows}[menu]\nmore_shaders = 1\nfaster_rays = 0\nshorter_waits = 0\nrt_faster = 0\n");
    assert_eq!(keys(&file("")), ["more_shaders", "rt_faster"]);
    assert_eq!(keys(&file("on_by_themselves = 1\n")), ["more_shaders", "faster_rays", "shorter_waits", "rt_faster"]);
    let of_now = share::render(&[share::Entry { section: share::MENU_SECTION, key: "faster_rays".into(), value: "0".into() }]);
    assert_eq!(keys(&of_now), ["faster_rays"]);
}

/// "Load more shaders at the start" is on by itself with an NVIDIA card and more than 16 GB, and counts from the next start on.
#[test]
fn more_shaders_at_the_start_are_a_row_for_nvidias_cards_alone() {
    let row = &extra::STARTS[extra::start("more_shaders").unwrap()];
    assert_eq!((row.first, row.values[0].0, row.values[1].0), (Some("XIAOHU_NATIVE_PC_RENDER_AHEAD_COMPLETE"), "0", "1"));
    let nvidia = crate::render::first_card().is_some_and(|(maker, _)| maker == 0x10de);
    assert!(extra::from_next_start(row.key));
    assert_eq!([base::begin::has(row.key), base::ready::start(row.key)], [nvidia; 2]);
    assert_eq!(by_itself(row.key) == "1", nvidia && !crate::system::ram::is_careful());
}

/// Nothing chosen is whoever can.
#[test]
fn who_generates_frames_is_in_the_simple_view() {
    use super::look::simple;
    assert!(simple("frame_generator") && simple("frame_generation") && !simple("fsr4_int8"));
}

#[test]
fn the_help_names_only_what_makes_pictures_here() {
    for key in ["upscaler", "frame_generation", "frame_generator"] {
        let def = SETTINGS.iter().find(|def| def.key == key).unwrap();
        for text in [menu::setting_about(def), def.about] {
            assert!(text.contains("DLSS") && !text.contains("DittoSR"), "{key}: {text}");
            assert_eq!(text.contains("MVFG"), key == "frame_generator", "{key}: {text}");
        }
    }
}

/// "Shorter shader waits" is on by itself but for a Radeon and Wine, counts from the next start on, and says on a Radeon why it is dim.
#[test]
fn shorter_waits_are_a_row_for_every_card_but_a_radeon() {
    let row = &extra::STARTS[extra::start("shorter_waits").unwrap()];
    assert_eq!((row.first, row.values[0].0, row.values[1].0), (Some("XIAOHU_NATIVE_PC_RENDER_RELATIVES"), "0", "1"));
    assert!(base::begin::has(row.key));
    let radeon = crate::render::first_card().is_some_and(|(maker, _)| maker == 0x1002);
    assert!(extra::from_next_start(row.key) && base::ready::start(row.key) != radeon);
    let i = extra::start(row.key).unwrap();
    assert!(extra::STARTS[i].store == extra::Store::Menu && i18n::lookup("look.start.shorter_waits.card").is_some());
    assert_eq!(by_itself(row.key) == "1", !radeon && !crate::panels::on_wine());
}

/// Options of another program that used to be listed here: choosing one wrote a value the readers take as "not ours" and leaves the default.
#[test]
fn the_lists_do_not_offer_the_other_programs_choices() {
    let gone: [(&str, &[&str]); 2] = [("upscaler", &["dittosr", "xess"]), ("frame_generator", &["ditto"])];
    for (key, gone) in gone {
        let def = SETTINGS.iter().find(|def| def.key == key).unwrap();
        for text in gone {
            assert!(!def.choices.iter().any(|c| c.text.eq_ignore_ascii_case(text)), "{key}: {text}");
        }
    }
}

#[test]
fn the_frame_generator_by_itself_is_named() {
    i18n::initialize(Some("en"));
    let opt = |key| Opt { def: SETTINGS.iter().find(|def| def.key == key).unwrap(), wanted: None, running: None, title: None, classic: None, env: None, ready: true };
    let text = opt("frame_generator").display_text(None).to_lowercase();
    assert!(text.contains("auto") && !text.contains("dlss"), "{text}");
    assert!(opt("upscaler").display_text(None).to_lowercase().contains("fsr"));
    assert_eq!(opt("frame_generation").def.target.layer_default(), Some("off"));
}

/// What stands around the rows, and why a row does nothing, is in every language's file, with the same places for numbers and names.
#[test]
fn the_words_around_the_rows_are_said_in_every_language() {
    const KEYS: [&str; 37] = [
        "look.strip.autosave",
        "look.strip.hold",
        "look.more.label",
        "look.more.about",
        "look.simple.optimize.about",
        "look.simple.expert.about",
        "look.save_more.label",
        "look.save_more.about",
        "look.tag.changed",
        "look.tag.cost.high",
        "look.tag.cost.medium",
        "look.tag.cost.low",
        "menu.choice.centered",
        "menu.choice.screen_edges",
        "look.upscaler.neural",
        "look.upscaler.fsr",
        "look.upscaler.fsr_fg",
        "look.not_ready.later",
        "look.not_ready.no_value",
        "look.not_ready.truekeys",
        "look.not_ready.movie_gate",
        "look.not_ready.chroma_scrub",
        "look.not_ready.rain_range",
        "look.not_ready.fly_keys_native",
        "look.not_ready.hud_placement",
        "look.not_ready.hud_scale",
        "look.shape.own",
        "look.note.not_kept",
        "look.note.menu_middle",
        "look.note.menu_moved",
        "look.note.rebind_cancelled",
        "look.note.rebind_cleared",
        "look.note.rebind_clear_failed",
        "look.note.rebound",
        "look.note.rebound_also",
        "look.note.rebound_unsaved",
        "look.neural.enabled.label",
    ];
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../locales");
    let texts = |name: &str| {
        let file = std::fs::read_to_string(folder.join(name)).unwrap();
        KEYS.map(|key| {
            let begins = format!("\"{key}\": \"");
            let line = file.lines().find_map(|line| line.trim().strip_prefix(&begins)).unwrap_or_else(|| panic!("{name}: {key}"));
            line.trim_end_matches(',').trim_end_matches('"').to_owned()
        })
    };
    let english = texts("en.json");
    let mut languages = 0;
    for entry in std::fs::read_dir(&folder).unwrap().flatten() {
        let name = entry.file_name().into_string().unwrap();
        if !name.ends_with(".json") || name == "en.json" {
            continue;
        }
        for ((key, says), original) in KEYS.iter().zip(texts(&name)).zip(&english) {
            assert!(!says.is_empty() && says != *original, "{name}: {key}: {says}");
            let holes = |text: &str| ["{0}", "{1}", "{2}"].map(|hole| text.matches(hole).count());
            assert_eq!(holes(&says), holes(original), "{name}: {key}");
        }
        languages += 1;
    }
    assert_eq!(languages, 11);
}

/// The sentences the program puts together in English and the menu shows in other languages (`i18n::said`) are found by their words: who changes one in the
/// source changes it in `locales` too, or it is shown in English again.
#[test]
fn what_is_found_by_its_english_words_is_still_said_so() {
    fn sources(at: &Path, all: &mut String) {
        for entry in std::fs::read_dir(at).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                sources(&path, all);
            } else if path.extension().is_some_and(|end| end == "rs") {
                all.push_str(&std::fs::read_to_string(&path).unwrap());
            }
        }
    }
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut all = std::fs::read_to_string(crates.join("src/rows.rs")).unwrap();
    for folder in ["src/panels/f1", "src/render"] {
        sources(&crates.join(folder), &mut all);
    }
    // (A text that goes on in the next line of the source is one.)
    let all: String = all.replace("\r\n", "\n").split("\\\n").map(str::trim_start).collect();
    let all = all.replace("\\\"", "\"");
    let english = std::fs::read_to_string(crates.join("../../locales/en.json")).unwrap();
    let sentences = english.lines().filter_map(|line| line.trim().strip_prefix("\"said.")?.split_once("\": \""));
    let mut gone = Vec::new();
    for (key, says) in sentences {
        let says = says.trim_end_matches(',').trim_end_matches('"').replace("\\\"", "\"").replace("\\\\", "\\");
        let parts = ["{0}", "{1}", "{2}", "{3}"].iter().fold(vec![says.as_str()], |parts, hole| parts.into_iter().flat_map(|part| part.split(hole)).collect());
        if !parts.iter().max_by_key(|part| part.len()).is_some_and(|part| all.contains(part)) {
            gone.push(key.to_owned());
        }
    }
    assert!(gone.is_empty(), "{gone:?}");
}

/// What was chosen in the launcher counts while nobody chose in the menu, and the simple view says so.
#[test]
fn what_the_launcher_says_is_not_shown_as_the_default() {
    let opt = |key: &str, classic: Option<&str>| Opt { def: SETTINGS.iter().find(|def| def.key == key).unwrap(), wanted: None, running: None, title: None, classic: classic.map(str::to_owned), env: None, ready: true };
    let name = |key, classic| look::name_of_nobodys(&opt(key, classic));
    assert!(name("frame_generation", Some("2x")).contains("2x"));
    // (In whatever language another test has just chosen.)
    assert!(name("frame_generation", None).ends_with([')', '）']) && !name("frame_generation", None).contains("2x") && !name("upscaler", None).is_empty());
    for key in ["reflex", "upscaler", "frame_rate"] {
        assert_ne!(name(key, Some("off")), name(key, None), "{key}");
    }
}

/// "Faster ray tracing on NVIDIA" is on by itself with such a card, counts from the next start on, stands beside "More fps with ray tracing", and is for NVIDIA's cards alone.
#[test]
fn faster_ray_tracing_is_a_row_for_nvidias_cards_alone() {
    let row = &extra::STARTS[extra::start("faster_rays").unwrap()];
    assert_eq!((row.first, row.values[0].0, row.values[1].0), (Some(crate::render::faster_rays::SWITCH), "0", "1"));
    assert_eq!(extra::start("faster_rays"), extra::start("rt_faster").map(|i| i + 1));
    let nvidia = crate::render::first_card().is_some_and(|(maker, _)| maker == 0x10de);
    assert!(extra::from_next_start(row.key) && i18n::lookup("look.start.faster_rays.card").is_some());
    assert_eq!([base::begin::has(row.key), base::ready::start(row.key)], [nvidia; 2]);
    assert_eq!(by_itself(row.key) == "1", nvidia);
    // (The other rows are asked nothing of the card by it.)
    assert!(base::begin::has("rt_faster") && base::begin::has("eight_gb") && !base::begin::has("no such row"));
}

/// "Leaner drawing of objects on NVIDIA" is off by itself, counts from the next start on, stands beside "More detail far away", and is for NVIDIA's cards alone.
#[test]
fn leaner_objects_is_a_row_for_nvidias_cards_alone() {
    let row = &extra::STARTS[extra::start("leaner_objects").unwrap()];
    assert_eq!((row.first, row.values[0].0, row.values[1].0), (Some(crate::render::leaner_objects::SWITCH), "0", "1"));
    assert_eq!(extra::start("leaner_objects"), extra::start("far_detail").map(|i| i + 1));
    let nvidia = crate::render::first_card().is_some_and(|(maker, _)| maker == 0x10de);
    assert!(extra::from_next_start(row.key));
    assert_eq!([base::begin::has(row.key), base::ready::start(row.key)], [nvidia; 2]);
}

#[test]
fn xess_choice_in_f1_follows_files_and_sm64_and_explains_when_missing() {
    let def = SETTINGS.iter().find(|def| def.key == "frame_generator").unwrap();
    let xess_idx = def.choices.iter().position(|c| c.text == "xess").expect("xess choice");
    let opt = |wanted| Opt { def, wanted, running: None, title: None, classic: None, env: None, ready: true };
    // Not ready and not saved: XeSS is hidden from the list.
    let hidden = look::opt_picks(&opt(None), false);
    assert!(!hidden.contains(&Some(xess_idx)));
    assert_eq!(hidden.len(), def.choices.len());
    // Ready (files present + SM 6.4+): XeSS is offered.
    let offered = look::opt_picks(&opt(None), true);
    assert!(offered.contains(&Some(xess_idx)));
    assert_eq!(offered.len(), def.choices.len() + 1);
    // Saved in settings.ini while files are missing: still shown so the player can see and change it.
    assert!(look::opt_picks(&opt(Some(xess_idx)), false).contains(&Some(xess_idx)));
    // Plain-words note when missing, suppressed if already offered or already stated in status.
    let missing = "Intel's XeSS frame generation files (libxess_fg.dll and libxell.dll) are missing. Choose Intel XeSS as the frame generator in the launcher: PLAY then asks once and fetches them from Intel (about 77 MB). Get-Intel-XeSS.cmd in the Xiaohu folder does the same by hand.";
    let note = look::xess_missing_note("frame_generator", Err(missing.into()), "Frame generation is off").unwrap();
    assert!(note.contains("libxess_fg.dll") && note.contains("Get-Intel-XeSS.cmd"), "{note}");
    assert_eq!(look::xess_missing_note("frame_generator", Err(missing.into()), &format!("No frame generation: XeSS: {missing}")), None);
    assert_eq!(look::xess_missing_note("frame_generator", Ok(()), ""), None);
    assert_eq!(look::xess_missing_note("upscaler", Err(missing.into()), ""), None);
}

/// (Part of the test below: the menu is open.)
fn words_of_an_input_method_reach_the_search(panels: &mut crate::panels::Panels) {
    use crate::panels::Event;
    let option = |key: &str| state().as_ref().unwrap().opts.iter().position(|o| o.def.key == key).unwrap();
    let language = option("language");
    let speak = |tag| {
        let choice = SETTINGS[language].choices.iter().position(|c| c.text == tag);
        menu::change(state().as_mut().unwrap(), language, choice);
        assert_eq!(i18n::language(), tag);
    };
    let mut hears = |event| panels.turn(Some(event), std::time::Instant::now());
    let words = |text: &str| Event::Text(text.into());
    let box_has = || look::searched(state().as_ref().unwrap());
    let found = || look::found(state().as_ref().unwrap());

    let _words = crate::panels::WORDS.write().unwrap_or_else(|e| e.into_inner());
    speak("zh-CN");
    let name = menu::setting_label(&SETTINGS[option("crowd_density")]).to_owned();
    assert!(!name.is_ascii(), "{name}");
    // Nobody asked for words: the window's input method stays away, and what comes all the same goes nowhere.
    hears(words(&name));
    assert_eq!((box_has(), takes_text()), (None, false));
    hears(Event::Key { vk: 0xBF, down: true });
    hears(Event::Key { vk: 0xBF, down: false });
    assert_eq!((box_has().as_deref(), takes_text()), (Some(""), true));
    // Word by word, as they are finished; a wide space is a space.
    let (first, rest) = name.split_at(name.chars().next().unwrap().len_utf8());
    hears(words(first));
    assert!(found().contains(&name), "{:?}", found());
    hears(words(rest));
    hears(words("\u{3000}"));
    assert_eq!(box_has(), Some(format!("{} ", name.to_lowercase())));
    assert!(found().contains(&name) && found().len() < 6, "{:?}", found());
    // What was typed before the method was done with it comes as plain letters, and finds the English names.
    for _ in 0..32 {
        hears(Event::Key { vk: 0x08, down: true });
        hears(Event::Key { vk: 0x08, down: false });
    }
    assert_eq!(box_has().as_deref(), Some(""));
    hears(words("Crowd"));
    assert!(box_has().as_deref() == Some("crowd") && found().contains(&name), "{:?}", found());
    hears(Event::Key { vk: 0x1B, down: true });
    hears(Event::Key { vk: 0x1B, down: false });
    assert!(box_has().is_none() && !takes_text() && menu_open());
    speak("en");
}

/// (Part of the test below: the menu is open.)
fn the_search_leads_to_the_benchmark(panels: &mut crate::panels::Panels) {
    use crate::panels::Event;
    let mut press = |vk| {
        for down in [true, false] {
            panels.turn(Some(Event::Key { vk, down }), std::time::Instant::now());
        }
    };
    let advisor = || look::tools_open(state().as_ref().unwrap());
    press(0xBF);
    for letter in *b"BENCHMARK" {
        press(letter);
    }
    let found = look::found(state().as_ref().unwrap());
    assert_eq!(found, [i18n::text("look.benchmark.label").to_owned()]);
    assert!(!advisor());
    // Its page is there, and the search box has none of its keys.
    press(0x0D);
    assert!(advisor() && look::searched(state().as_ref().unwrap()).is_none() && !takes_text());
    press(0x1B);
    assert!(!advisor() && menu_open());
}

/// (Part of the test below: the menu is open.) Right opens the page of the player's own profiles, as Enter does (and a click: [`a_click_on_a_row_does_what_enter_does`]).
fn a_click_opens_my_profiles(panels: &mut crate::panels::Panels) {
    use crate::panels::Event;
    let mut press = |vk| {
        for down in [true, false] {
            panels.turn(Some(Event::Key { vk, down }), std::time::Instant::now());
        }
    };
    let page = || look::tools_open(state().as_ref().unwrap());
    press(0xBF);
    for letter in *b"RENAME" {
        press(letter);
    }
    assert_eq!(look::found(state().as_ref().unwrap()), [i18n::text("look.mine.label").to_owned()]);
    assert!(!page());
    look::act_on(state().as_mut().unwrap(), RIGHT);
    assert!(page() && look::searched(state().as_ref().unwrap()).is_none());
    press(0x1B);
    assert!(!page() && menu_open());
}

/// Row `at` of page `tab`, pressed once: what that left behind. All of it is taken back.
fn pressed(tab: usize, at: usize, press: impl Fn(&mut State, overlay::dmenu::Hit)) -> String {
    fn clean(s: &mut State) {
        look::stop_finding(s);
        menu::stop_rebind(s);
        tools::close_list();
        if look::tools_open(s) {
            look::act_on(s, BACK);
        }
        s.menu.note = None;
    }
    let mut guard = state();
    let s = guard.as_mut().unwrap();
    clean(s);
    let hit = look::point_to(s, tab, at);
    press(s, hit);
    let left = look::left_by(s);
    clean(s);
    left
}

/// (Part of the test below: the menu is open.) Whatever a row opens, asks or starts, the mouse does it too. Until 4.3.0 a click came as Right, which does
/// nothing on "Tune my PC".
fn a_click_on_a_row_does_what_enter_does(output: [u32; 2]) {
    use look::Item;
    use overlay::dmenu::{Hit, hit_at};
    let was_expert = state().as_ref().unwrap().menu.look.expert;
    if !was_expert {
        look::toggle_expert(state().as_mut().unwrap());
    }
    let rows = || look::all_rows(state().as_ref().unwrap());
    let place = |wanted: Item| rows().into_iter().find(|&(.., item)| item == wanted).map(|(tab, at, _)| (tab, at));

    // The rows that open a page or a list, ask for a second press, or wait for a key or a button. (Not those that write files or open a window.)
    let a_bind = rows().into_iter().map(|(.., item)| item).find(|item| matches!(item, Item::Bind(_)));
    let opens = [Item::Tune, Item::Benchmark, Item::MyProfiles, Item::KeybindPresets, Item::ResetControls, Item::PadFind, Item::PadMap];
    let mut compared = Vec::new();
    for item in opens.into_iter().chain(a_bind) {
        let Some((tab, at)) = place(item) else { continue };
        let nothing = pressed(tab, at, |_, _| ());
        let enter = pressed(tab, at, |s, _| look::act_on(s, CONFIRM));
        assert_ne!(enter, nothing, "{item:?}: Enter");
        assert_eq!(pressed(tab, at, |s, hit| look::click(s, hit)), enter, "{item:?}");
        compared.push(item);
    }
    // (With TrueKeys the page leaves out the rows of our own controls: `base::ready::left_out`.)
    let there = |item: &Item| compared.contains(item) || base::ready::left_out(*item);
    assert!([Item::Tune, Item::MyProfiles, Item::KeybindPresets, Item::ResetControls].iter().all(there), "{compared:?}");

    // Off and on: both turn it over, once.
    let vignette = extra::start("vignette").unwrap();
    let changes = !extra::fixed(vignette) && base::ready::not_ready(state().as_ref().unwrap(), Item::Start(vignette)).is_none();
    if changes
        && let Some((tab, at)) = place(Item::Start(vignette))
    {
        let now = || extra::current(state().as_ref().unwrap(), vignette);
        let before = now();
        pressed(tab, at, |s, _| look::act_on(s, CONFIRM));
        let other = now();
        assert_ne!(other, before);
        pressed(tab, at, |s, hit| look::click(s, hit));
        assert_eq!(now(), before);
        pressed(tab, at, |s, hit| look::click(s, hit));
        assert_eq!(now(), other);
        extra::clear(state().as_mut().unwrap(), vignette);
    }

    // Of many values a click takes the next, and Enter opens their list, where a click takes the one it is on.
    let crowd = state().as_ref().unwrap().opts.iter().position(|o| o.def.key == "crowd_density").unwrap();
    if state().as_ref().unwrap().opts[crowd].env.is_none() {
        let (tab, at) = place(Item::Opt(crowd)).expect("the crowd has a row");
        let wanted = || state().as_ref().unwrap().opts[crowd].wanted;
        menu::change(state().as_mut().unwrap(), crowd, None);
        pressed(tab, at, |s, hit| look::click(s, hit));
        assert_ne!(wanted(), None);
        menu::change(state().as_mut().unwrap(), crowd, None);
        pressed(tab, at, |s, _| {
            look::act_on(s, CONFIRM);
            assert!(s.menu.look.choosing.is_some() && s.opts[crowd].wanted.is_none());
            look::click(s, Hit::Value(2));
            assert!(s.menu.look.choosing.is_none());
        });
        assert_eq!(wanted(), menu::pick(2));
        menu::change(state().as_mut().unwrap(), crowd, None);
    }

    // The whole way, from the window's message on: found in the picture, clicked there.
    let point_to = |item: Item| {
        let (tab, at) = place(item).unwrap_or_else(|| panic!("{item:?} is on no page"));
        look::point_to(state().as_mut().unwrap(), tab, at)
    };
    let click_on = |hit: Hit| {
        menu::show(state().as_ref().unwrap());
        let pane = overlay::painted((output[0], output[1])).unwrap();
        let points = (0..pane.size[1]).step_by(6).flat_map(|y| (0..pane.size[0]).step_by(40).map(move |x| (x, y)));
        let (x, y) = points.map(|(x, y)| (pane.at[0] + x, pane.at[1] + y)).find(|&point| hit_at(point) == Some(hit)).expect("the row is in the picture");
        let click = ((x as i32, y as i32), (output[0] as i32, output[1] as i32));
        base::mouse::clicked(click);
        input_with_state(0, 0, &[]);
        click
    };
    // A second press on the same place, so long after the first. (The picture takes its own time, so the first is put so far back.)
    let again = |click: base::mouse::MenuClick, after: std::time::Duration| {
        overlay::painted((output[0], output[1])).unwrap();
        look::last_press_was(state().as_mut().unwrap(), after);
        base::mouse::clicked(click);
        input_with_state(0, 0, &[]);
    };
    let at_once = std::time::Duration::ZERO;
    let note = || state().as_ref().unwrap().menu.note.clone();

    // A double click on a row that asks leaves the question standing.
    let click = click_on(point_to(Item::ResetControls));
    assert_eq!(note().as_deref(), Some(i18n::text("look.reset_controls.again")));
    again(click, at_once);
    assert_eq!(note().as_deref(), Some(i18n::text("look.reset_controls.again")));
    // So it does on a page of the tools, and a click after the time of a double click is the answer. (The section has its defaults already.)
    point_to(Item::Opt(crowd));
    look::click(state().as_mut().unwrap(), Hit::More);
    let click = click_on(Hit::Row { row: 6, back: false, tag: false });
    let question = note();
    assert!(look::studio::asks(state().as_ref().unwrap()) && question.is_some());
    again(click, at_once);
    assert!(look::studio::asks(state().as_ref().unwrap()) && note() == question);
    again(click, look::double_click());
    assert!(!look::studio::asks(state().as_ref().unwrap()) && note().is_some() && note() != question, "{:?}", note());
    look::act_on(state().as_mut().unwrap(), BACK);

    // A double click on a key's row makes no button its key, and it still listens.
    if let Some(Item::Bind(control)) = a_bind {
        use windows_sys::Win32::UI::WindowsAndMessaging::WM_LBUTTONDOWN;
        const NO_KEYS: &[u8] = &[];
        let keys = || base::mouse::format_binding(base::mouse::CONTROLS[control].key);
        let listens = || menu::rebinding(state().as_ref().unwrap());
        let before = keys();
        click_on(point_to(Item::Bind(control)));
        let counts = base::mouse::live_enabled() && base::ready::not_ready(state().as_ref().unwrap(), Item::Bind(control)).is_none();
        if !counts {
            // (The row only says why then. The listening is the same.)
            assert_eq!(listens(), None);
            menu::start_rebind(state().as_mut().unwrap(), control, false);
        }
        assert_eq!(listens(), Some(control));
        menu::mouse_began_rebind(state().as_mut().unwrap());
        xiaohu_native_input::window_message(0, WM_LBUTTONDOWN, 0, 0);
        for held in [NO_KEYS, b"K", NO_KEYS] {
            input_with_state(0, 0, held);
            assert_eq!((listens(), keys()), (Some(control), before.clone()));
        }
        // After that it takes one: here Esc, which ends it.
        menu::double_click_is_over(state().as_mut().unwrap());
        for held in [NO_KEYS, &[0x1b], NO_KEYS, NO_KEYS] {
            input_with_state(0, 0, held);
        }
        assert_eq!((listens(), keys()), (None, before));
    }
    if !was_expert {
        look::toggle_expert(state().as_mut().unwrap());
    }

    // In the menu as it is for everybody. (The second press of a double click is not one on the page that is there now.)
    let open = || look::tools_open(state().as_ref().unwrap());
    for item in [Item::Tune, Item::MyProfiles] {
        assert!(!open());
        let click = click_on(point_to(item));
        assert!(open(), "{item:?}");
        let left = || look::left_by(state().as_ref().unwrap());
        let before = left();
        again(click, at_once);
        assert!(open() && left() == before, "{}", left());
        look::act_on(state().as_mut().unwrap(), BACK);
    }
}

/// (Part of the test below: the menu is open.) In the middle and at a side.
fn the_logs_zip_is_in_the_simple_footer(output: [u32; 2], pictures: Option<&Path>) {
    use overlay::dmenu::{BarSpot, Hit, hit_at};
    for place in ["middle", "left"] {
        menu::set_value(state().as_mut().unwrap(), "menu_layout", Some(place));
        menu::show(state().as_ref().unwrap());
        let pane = overlay::painted((output[0], output[1])).unwrap();
        if let Some(to) = pictures {
            png(&to.join(format!("footer-{place}.png")), output, &pane);
        }
        let all: Vec<Hit> = (0..pane.size[1]).step_by(6).flat_map(|y| (0..pane.size[0]).step_by(12).map(move |x| (x, y))).filter_map(|(x, y)| hit_at((pane.at[0] + x, pane.at[1] + y))).collect();
        for button in [Hit::Bar(BarSpot::Zip), Hit::More, Hit::Bar(BarSpot::Close), Hit::Bar(BarSpot::Save), Hit::Bar(BarSpot::SaveMore)] {
            assert!(all.contains(&button), "{place}: {button:?}");
        }
    }
    menu::set_value(state().as_mut().unwrap(), "menu_layout", None);
    menu::show(state().as_ref().unwrap());
    overlay::painted((output[0], output[1])).unwrap();
}

/// (Part of the test below: the menu is open.)
fn the_mouse_reaches_the_lines_of_a_list(output: [u32; 2]) {
    use overlay::dmenu::{Hit, hit_at};
    let note = || state().as_ref().unwrap().menu.note.clone();
    let picked = || tools::list_view(state().as_ref().unwrap()).map(|list| list.picked);
    // Where line `n` is: found in the picture, under a heading of its own.
    let line = |n: usize| {
        // (As the menu does behind every click: before that the picture is the tab's, whose first line may be the presets.)
        menu::show(state().as_ref().unwrap());
        let pane = overlay::painted((output[0], output[1])).unwrap();
        let points = (0..pane.size[1]).step_by(6).flat_map(|y| (0..pane.size[0]).step_by(40).map(move |x| (x, y)));
        points.map(|(x, y)| (pane.at[0] + x, pane.at[1] + y)).filter_map(hit_at).find(|hit| matches!(hit, Hit::Row { row, .. } if *row == n + 1)).unwrap_or_else(|| panic!("line {n} is nowhere"))
    };
    let click = |n| {
        let hit = line(n);
        look::click(state().as_mut().unwrap(), hit);
    };
    let again = i18n::text("look.import_save.again");
    tools::open_import_of(&["one.zip", "two.zip"]);
    // The first click picks and asks; on another line it asks again.
    click(1);
    assert_eq!((picked(), note().as_deref()), (Some(1), Some(again)));
    click(0);
    assert_eq!((picked(), note().as_deref()), (Some(0), Some(again)));
    // BACK, behind the saves.
    click(2);
    assert_eq!(picked(), None);
    // Without a save the line that says so does nothing.
    tools::open_import_of(&[]);
    click(0);
    assert_eq!(picked(), Some(1));
    click(1);
    assert_eq!(picked(), None);
    // Another tab leaves the list.
    tools::open_import_of(&["one.zip"]);
    look::click(state().as_mut().unwrap(), Hit::Tab(0));
    assert_eq!(picked(), None);
}

/// (Part of the test below: the menu is open.) F1 opens on its first page. Each row there is a row of the pages behind it: what is set here is set there, and
/// the other way round; by keys, a pad's buttons (which come as the same presses) and the mouse.
fn the_first_page_does_what_the_other_pages_do(output: [u32; 2], pictures: Option<&Path>) {
    use look::Item;
    use overlay::dmenu::{Hit, hit_at};
    let with = |act: &mut dyn FnMut(&mut State)| act(state().as_mut().unwrap());
    let press = |what| with(&mut |s| look::act_on(s, what));
    let page = || look::page_now(state().as_ref().unwrap());
    let again = || {
        with(&mut |s| {
            menu::close(s);
            menu::open_now(s);
        });
    };
    let paints = |name: &str| {
        menu::show(state().as_ref().unwrap());
        let pane = overlay::painted((output[0], output[1])).expect("the page can be painted");
        if let Some(to) = pictures {
            png(&to.join(format!("front-{name}.png")), output, &pane);
        }
        pane
    };
    let option = |key: &str| state().as_ref().unwrap().opts.iter().position(|o| o.def.key == key).unwrap();
    let start = |key: &str| extra::start(key).unwrap();
    let rows = || look::all_rows(state().as_ref().unwrap());
    let here = || rows().into_iter().filter(|(tab, ..)| *tab == 0).map(|(.., item)| item).collect::<Vec<_>>();
    let goes_to = |item: Item| {
        let (tab, at, _) = rows().into_iter().find(|&(tab, _, there)| tab == 0 && there == item).unwrap_or_else(|| panic!("{item:?} is not on the first page"));
        look::point_to(state().as_mut().unwrap(), tab, at)
    };

    again();
    assert_eq!(page(), 0, "F1 opens on its first page");
    let (fg, reflex) = (Item::Opt(option("frame_generation")), Item::Opt(option("reflex")));
    let mut expected = vec![Item::Tune, Item::Start(start("fps60")), Item::Start(start("extra_fps")), Item::Sharp, Item::Way, Item::Rays, fg, reflex, Item::Screen, Item::AllSettings];
    // (Reflex is NVIDIA's.)
    if !base::begin::nvidia_draws() {
        expected.retain(|item| *item != reflex);
    }
    assert_eq!(here(), expected);
    // What is not one of its own is the row of another page itself, and that page still has it.
    for item in [fg, reflex, Item::Start(start("fps60")), Item::Start(start("extra_fps")), Item::Tune] {
        assert!(rows().iter().any(|&(tab, _, there)| tab > 0 && there == item), "{item:?}");
    }
    // Every row is in the picture, for the mouse.
    let pane = paints("page");
    let points = (0..pane.size[1]).step_by(6).flat_map(|y| (0..pane.size[0]).step_by(40).map(move |x| (pane.at[0] + x, pane.at[1] + y)));
    let hit: std::collections::BTreeSet<usize> = points.filter_map(hit_at).filter_map(|hit| if let Hit::Row { row, .. } = hit { Some(row) } else { None }).collect();
    assert_eq!(hit, (0..expected.len()).collect());

    // "Sharper or faster" is the render scale.
    let scale = option("upscaler_mode");
    let offered = |item| look::front::values(state().as_ref().unwrap(), item);
    let free = |o: usize| state().as_ref().unwrap().opts[o].env.is_none();
    if free(scale) && offered(Item::Sharp).is_some() {
        let wanted = || state().as_ref().unwrap().opts[scale].wanted;
        let mode = |percent| render_scale::pick(&SETTINGS[scale], percent);
        // A percent of the player's own stays at a click, Left and Right: each opens the list, and only what is picked there counts.
        with(&mut |s| menu::change(s, scale, mode(100)));
        let row = goes_to(Item::Sharp);
        let lists = || state().as_ref().unwrap().menu.look.choosing;
        for what in [None, Some(LEFT), Some(RIGHT)] {
            match what {
                None => with(&mut |s| look::click(s, row)),
                Some(key) => press(key),
            }
            assert_eq!((lists(), wanted()), (Some(3), mode(100)), "{what:?}");
            press(BACK);
            assert_eq!((lists(), wanted()), (None, mode(100)), "{what:?}");
        }
        for (at, percent) in [67, 58, 50].into_iter().enumerate() {
            press(CONFIRM);
            assert!(state().as_ref().unwrap().menu.look.choosing.is_some());
            with(&mut |s| look::click(s, Hit::Value(at)));
            assert_eq!((wanted(), offered(Item::Sharp)), (mode(percent), Some((3, at))));
        }
        // Left goes to the sharper ones, a click to the next, round at the end.
        press(LEFT);
        assert_eq!(wanted(), mode(58));
        let row = goes_to(Item::Sharp);
        for percent in [50, 67] {
            with(&mut |s| look::click(s, row));
            assert_eq!(wanted(), mode(percent));
        }
        // A percent of another page is shown as the player's own choice, and the list does not change it.
        with(&mut |s| menu::change(s, scale, mode(71)));
        assert_eq!(offered(Item::Sharp), Some((4, 3)));
        press(CONFIRM);
        paints("sharp");
        press(CONFIRM);
        assert_eq!(wanted(), mode(71));
        press(RESET);
        assert_eq!(wanted(), None);
    }
    // "Change" opens the list of what works here, and Left and Right do nothing on it.
    let upscaler = option("upscaler");
    if free(upscaler) {
        let wanted = || state().as_ref().unwrap().opts[upscaler].wanted;
        let before = wanted();
        goes_to(Item::Way);
        for what in [LEFT, RIGHT] {
            press(what);
            assert_eq!(wanted(), before);
        }
        press(CONFIRM);
        paints("change");
        let (n, _) = offered(Item::Way).unwrap();
        with(&mut |s| look::click(s, Hit::Value(n - 1)));
        if n > 1 {
            assert_eq!(wanted().map(|i| SETTINGS[upscaler].choices[i].text), Some("off"), "the last is the game's own way");
        }
        press(RESET);
        assert_eq!(wanted(), None);
    }
    // Ray tracing, as on or off.
    let rays = start("ray_tracing");
    if offered(Item::Rays).is_some() {
        let word = || extra::STARTS[rays].values[extra::shown(state().as_ref().unwrap(), rays)].0;
        let row = goes_to(Item::Rays);
        let was = word() != "off";
        press(CONFIRM);
        assert_eq!(word(), if was { "off" } else { "hardware" });
        with(&mut |s| look::click(s, row));
        assert_eq!(word(), if was { "hardware" } else { "off" });
        press(RESET);
    }
    // The screen has a page of its own, and back leads to the row that opened it; once more, and the menu is closed.
    goes_to(Item::Screen);
    press(CONFIRM);
    assert_eq!(here(), [Item::Opt(option("resolution")), Item::Start(start("hdr")), Item::Opt(option("frame_rate")), Item::ToFront]);
    paints("screen");
    // In words for players: no "title", and nothing of back buffers.
    let (values, says) = look::reads(state().as_ref().unwrap());
    assert!(values.iter().all(|value| !value.to_lowercase().starts_with("title")), "{values:?}");
    assert_eq!(says, i18n::text("look.front.size.about"));
    press(BACK);
    assert!(menu_open() && here() == expected);
    press(CONFIRM);
    for _ in 0..3 {
        press(DOWN);
    }
    press(CONFIRM);
    assert!(menu_open() && here() == expected);
    press(BACK);
    assert!(!menu_open());
    with(&mut |s| menu::open_now(s));
    // The search finds the rows of the other pages by their names here.
    for (words, label) in [("sharper or faster", menu::setting_label(&SETTINGS[scale])), ("real light", extra::words("ray_tracing", "label")), ("extra-smooth", menu::setting_label(&SETTINGS[option("frame_generation")]))] {
        with(&mut |s| {
            look::search_input(s, &[0xBF]);
            look::typed(s, words);
        });
        assert!(look::found(state().as_ref().unwrap()).iter().any(|name| name == label), "{words}: {label}");
        with(&mut |s| {
            look::search_input(s, &[0x1B]);
        });
    }
    // "All settings" leads to the pages as they were.
    goes_to(Item::AllSettings);
    press(CONFIRM);
    assert_eq!(page(), 1);
    // Who wants it opens F1 on the page he left.
    let opens = start("menu_opens");
    for (to, comes) in [(1, 3), (0, 0)] {
        with(&mut |s| extra::set(s, opens, to));
        with(&mut |s| look::click(s, Hit::Tab(3)));
        again();
        assert_eq!(page(), comes);
    }
    // (For whoever looks at them: the languages with the longest words, in the box and as a column. The tools' pages too.)
    if pictures.is_some() {
        let _words = crate::panels::WORDS.write().unwrap_or_else(|e| e.into_inner());
        let language = option("language");
        let speaks = |tag: &str| with(&mut |s| menu::change(s, language, SETTINGS[language].choices.iter().position(|c| c.text == tag)));
        for tag in ["pt-BR", "fr", "ru"] {
            speaks(tag);
            for place in ["middle", "left"] {
                with(&mut |s| menu::set_value(s, "menu_layout", Some(place)));
                for tab in [0, 2, 5] {
                    with(&mut |s| look::click(s, Hit::Tab(tab)));
                    paints(&format!("{tag}-{place}-{tab}"));
                }
                with(&mut |s| look::click(s, Hit::More));
                paints(&format!("{tag}-{place}-tools"));
                press(BACK);
            }
        }
        speaks("en");
        with(&mut |s| {
            menu::set_value(s, "menu_layout", None);
            look::click(s, Hit::Tab(0));
        });
        paints("end");
    }
}

/// (Part of the test below: the menu is open.) The first switch for mods asks, and only a clear yes is one.
fn mods_are_asked_about_first(folder: &Path) {
    use super::mods::{Which, any_on, set};
    let set_outside = ["XIAOHU_NATIVE_MODS", "XIAOHU_NATIVE_VISE", "XIAOHU_NATIVE_NO_MODS", "XIAOHU_NO_MODS", "VICTORY_NO_MODS"];
    if set_outside.iter().any(|name| std::env::var_os(name).is_some()) {
        return;
    }
    let kept = || std::fs::read_to_string(folder.join("menu_style.ini")).unwrap();
    let has = |line: &str| kept().lines().any(|there| there == line);
    let wants = |which, on| set(state().as_mut().unwrap(), which, on);
    let press = |what| look::act_on(state().as_mut().unwrap(), what);
    let question = || tools::list_view(state().as_ref().unwrap()).map(|list| (list.title, list.picked));
    let asked = Some((i18n::text("look.mods.ask.title").to_owned(), 0));
    assert!(!any_on(state().as_ref().unwrap()));
    // No is picked at first: Enter at once, or Back, changes nothing.
    for answer in [CONFIRM, BACK] {
        wants(Which::Plain, true);
        assert_eq!(question(), asked);
        press(answer);
        assert!(question().is_none() && !has("mods = 1") && !any_on(state().as_ref().unwrap()));
    }
    wants(Which::Plain, true);
    press(DOWN);
    press(CONFIRM);
    assert!(question().is_none() && has("mods = 1") && !has("vise = 1"), "{}", kept());
    assert_eq!(mods_kept(&folder.join("settings.ini")), crate::mods::Kept { plain: true, vise: false });
    // Whoever has said yes is not asked for the other.
    wants(Which::Vise, true);
    assert!(question().is_none() && has("vise = 1"), "{}", kept());
    // Off needs no question, and after that a yes is wanted again.
    wants(Which::Vise, false);
    wants(Which::Plain, false);
    assert!(!kept().contains("mods") && has("vise = 0"), "{}", kept());
    wants(Which::Vise, true);
    assert_eq!(question(), asked);
    press(BACK);
    // Every setting back to its default is off, too.
    wants(Which::Plain, true);
    press(DOWN);
    press(CONFIRM);
    super::mods::reset(state().as_mut().unwrap());
    assert!(!any_on(state().as_ref().unwrap()) && !kept().contains("mods"), "{}", kept());
}

/// (The menu and its settings are there once in a program, so all of it is one test.)
#[test]
fn the_menu_opens_changes_what_it_shows_and_closes() {
    let _alone = crate::panels::lock(&crate::panels::ALONE);
    let folder = std::env::temp_dir().join(format!("xiaohu-native-menu-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("menu_style.ini"), "language = en\n").unwrap();
    let file = folder.join("settings.ini");
    crate::settings::load(file.clone());
    load(file.clone());
    let output = [2560, 1440];
    let press = |what| {
        input_with_state(what, 0, &[]);
        input_with_state(0, 0, &[])
    };
    assert!(!input_with_state(0, 0, &[]) && overlay::painted((output[0], output[1])).is_none());
    assert!(press(TOGGLE) && menu_open());

    tools::list_clicks();

    let pictures = std::env::var_os("XIAOHU_NATIVE_TEST_PICTURES").map(PathBuf::from);
    for page in 0..12 {
        let pane = overlay::painted((output[0], output[1])).expect("the menu can be painted");
        assert!(pane.texels.iter().any(|t| t >> 24 == 255) && pane.at[0] + pane.size[0] <= output[0] && pane.at[1] + pane.size[1] <= output[1]);
        if let Some(to) = &pictures {
            png(&to.join(format!("menu-{page:02}.png")), output, &pane);
        }
        press(NEXT_PAGE);
    }

    the_logs_zip_is_in_the_simple_footer(output, pictures.as_deref());

    // A key that goes down and up at once counts once, however long nobody looks.
    let mut panels = crate::panels::Panels::default();
    words_of_an_input_method_reach_the_search(&mut panels);
    the_search_leads_to_the_benchmark(&mut panels);
    a_click_opens_my_profiles(&mut panels);
    a_click_on_a_row_does_what_enter_does(output);
    the_mouse_reaches_the_lines_of_a_list(output);
    mods_are_asked_about_first(&folder);
    the_first_page_does_what_the_other_pages_do(output, pictures.as_deref());
    super::tune::runs_are_taken_kept_and_undone(output, pictures.as_deref());
    let mut key = |vk, down| panels.turn(Some(crate::panels::Event::Key { vk, down }), std::time::Instant::now());
    let page = || look::page_now(state().as_ref().unwrap());
    let before = page();
    key(0x22, true);
    key(0x22, false);
    assert_eq!(page(), before + 1);
    key(0x21, true);
    key(0x21, false);
    assert_eq!(page(), before);

    // What is chosen in it is in the settings, and in their file.
    let option = |key: &str| state().as_ref().unwrap().opts.iter().position(|o| o.def.key == key).unwrap();
    let kept = || std::fs::read_to_string(&file).unwrap();
    let crowd = option("crowd_density");
    menu::change(state().as_mut().unwrap(), crowd, Some(0));
    let word = SETTINGS[crowd].choices[0].text;
    assert!(kept().contains(&format!("crowd_density = {word}")), "{}", kept());
    // The render scale's bar: nothing is written while it moves, one value when it is let go, and a mode by its name.
    let scale = option("upscaler_mode");
    if state().as_ref().unwrap().opts[scale].env.is_none() {
        let line = |text: String| text.lines().find(|l| l.starts_with("upscaler_mode")).unwrap_or_default().to_owned();
        for (right, word) in [(true, "0.71"), (false, "quality")] {
            let before = line(kept());
            for _ in 0..4 {
                render_scale::key(state().as_mut().unwrap(), scale, right, std::time::Instant::now());
            }
            assert_eq!(line(kept()), before);
            render_scale::give(state().as_mut().unwrap());
            assert_eq!(line(kept()), format!("upscaler_mode = {word}"));
        }
        // Moved and brought back, it is no choice.
        menu::change(state().as_mut().unwrap(), scale, None);
        for right in [true, false] {
            render_scale::key(state().as_mut().unwrap(), scale, right, std::time::Instant::now());
        }
        render_scale::give(state().as_mut().unwrap());
        assert_eq!(line(kept()), "upscaler_mode = default");
        // Undo brings back a percent that is no mode, too.
        for percent in [71, 50] {
            menu::change(state().as_mut().unwrap(), scale, render_scale::pick(&SETTINGS[scale], percent));
            look::studio::remember(state().as_mut().unwrap());
        }
        look::studio::undo(state().as_mut().unwrap());
        assert_eq!(line(kept()), "upscaler_mode = 0.71");
        menu::change(state().as_mut().unwrap(), scale, None);
        look::studio::remember(state().as_mut().unwrap());
    }
    // Undo takes back all that "Like a PS5 Pro" set, and another preset what only that one raises.
    {
        let row = extra::start(picture::PRESET).unwrap();
        let place = |name: &str| extra::STARTS[row].values.iter().position(|(value, _)| *value == name).unwrap();
        let all = || {
            let guard = state();
            let s = guard.as_ref().unwrap();
            (s.opts.iter().map(|o| o.wanted).collect::<Vec<_>>(), extra::current(s, row), menu::series_s(s))
        };
        let light = ["global_illumination_quality", "reflection_quality", "bvh_quality"].map(option);
        let sharper = option("sharper_textures");
        let raised = || light.map(|o| state().as_ref().unwrap().opts[o].wanted);
        look::studio::remember(state().as_mut().unwrap());
        let before = all();
        for from in ["pro", "max"] {
            picture::apply_preset(state().as_mut().unwrap(), row, place(from));
            look::studio::remember(state().as_mut().unwrap());
            assert!(all() != before, "{from}");
            look::studio::undo(state().as_mut().unwrap());
            assert_eq!(all(), before, "{from} undo");
            assert_eq!(raised(), [None; 3], "{from} undo light");
            assert!(state().as_ref().unwrap().opts[sharper].wanted.is_none(), "{from} undo sharper");
            for back in ["high", "custom"] {
                picture::apply_preset(state().as_mut().unwrap(), row, place(from));
                picture::apply_preset(state().as_mut().unwrap(), row, place(back));
                assert_eq!(raised(), [None; 3], "{from} -> {back} light");
                assert!(state().as_ref().unwrap().opts[sharper].wanted.is_none(), "{from} -> {back} sharper");
            }
            look::studio::remember(state().as_mut().unwrap());
            look::studio::undo(state().as_mut().unwrap());
            assert_eq!(all(), before, "{from} restore");
        }
        // A manual change to sharper_textures while on Max stays intact when switching to another preset.
        let sharper_off = state().as_ref().unwrap().opts[sharper].def.choices.iter().position(|c| c.text == "off").unwrap();
        picture::apply_preset(state().as_mut().unwrap(), row, place("max"));
        menu::change(state().as_mut().unwrap(), sharper, Some(sharper_off));
        picture::apply_preset(state().as_mut().unwrap(), row, place("high"));
        assert_eq!(state().as_ref().unwrap().opts[sharper].wanted, Some(sharper_off));
        look::studio::remember(state().as_mut().unwrap());
        look::studio::undo(state().as_mut().unwrap());
        assert_eq!(all(), before);
        // "Photographic" takes all of its extras back on another preset, on Custom, and on Undo.
        let crisp = extra::start("crisp_shadows").unwrap();
        let aniso = extra::start("aniso").unwrap();
        let before_starts = {
            let guard = state();
            let s = guard.as_ref().unwrap();
            (extra::current(s, crisp), extra::current(s, aniso))
        };
        let photo_cleared = || {
            let guard = state();
            let s = guard.as_ref().unwrap();
            s.opts[sharper].wanted.is_none()
                && light.iter().all(|&o| s.opts[o].wanted.is_none())
                && (extra::current(s, crisp), extra::current(s, aniso)) == before_starts
        };
        picture::apply_preset(state().as_mut().unwrap(), row, place("photo"));
        look::studio::remember(state().as_mut().unwrap());
        assert!(all() != before);
        look::studio::undo(state().as_mut().unwrap());
        assert_eq!(all(), before);
        assert!(photo_cleared());
        for back in ["high", "custom"] {
            picture::apply_preset(state().as_mut().unwrap(), row, place("photo"));
            picture::apply_preset(state().as_mut().unwrap(), row, place(back));
            assert!(photo_cleared(), "photo -> {back}");
        }
        look::studio::remember(state().as_mut().unwrap());
        look::studio::undo(state().as_mut().unwrap());
        assert_eq!(all(), before);
        // Preset leaves RR and FG unchanged, flags them via ask_stay, keeps them on BACK, and turns them off on CONFIRM.
        let fg = option("frame_generation");
        let rr = extra::start("ray_reconstruction").unwrap();
        let fg_2x = state().as_ref().unwrap().opts[fg].def.choices.iter().position(|c| c.text == "2x").unwrap();
        let rr_on = extra::STARTS[rr].values.iter().position(|(v, _)| *v == "1").unwrap();
        menu::change(state().as_mut().unwrap(), fg, Some(fg_2x));
        extra::set(state().as_mut().unwrap(), rr, rr_on);
        picture::apply_preset(state().as_mut().unwrap(), row, place("pro"));
        assert_eq!(state().as_ref().unwrap().menu.look.ask_stay, Some((true, true)));
        look::act_on(state().as_mut().unwrap(), menu::BACK);
        assert_eq!(state().as_ref().unwrap().menu.look.ask_stay, None);
        assert_eq!(picture::stays_on(state().as_ref().unwrap()), Some((true, true)));
        picture::apply_preset(state().as_mut().unwrap(), row, place("pro"));
        look::act_on(state().as_mut().unwrap(), menu::CONFIRM);
        assert_eq!(state().as_ref().unwrap().menu.look.ask_stay, None);
        assert_eq!(picture::stays_on(state().as_ref().unwrap()), None);
        look::studio::undo(state().as_mut().unwrap());
    }
    let row = extra::start("vignette").unwrap();
    let before = extra::current(state().as_ref().unwrap(), row);
    extra::set(state().as_mut().unwrap(), row, 1 - before);
    assert_eq!(extra::current(state().as_ref().unwrap(), row), 1 - before);
    // Taken back, a row that is one of the settings is what that is by itself, and not the row's first value.
    for (key, usual) in [("vignette", "1"), ("depth_of_field", "0"), ("sharpener", "rcas")] {
        let row = extra::start(key).unwrap();
        if extra::fixed(row) {
            continue;
        }
        extra::set(state().as_mut().unwrap(), row, 0);
        assert_eq!(extra::current(state().as_ref().unwrap(), row), 0, "{key}");
        assert!(extra::clear(state().as_mut().unwrap(), row));
        let now = extra::current(state().as_ref().unwrap(), row);
        assert_eq!(extra::STARTS[row].values[now].0, usual, "{key}");
    }
    assert!(!extra::clear(state().as_mut().unwrap(), extra::start("view_notice").unwrap()), "the menu's own file keeps that one");
    // Alt+Enter is the window's row: the row says what is on the screen, and the file has it for the next start.
    let row = extra::start("display_mode").unwrap();
    for (whole, shown, line) in [(false, 0, "display_mode = windowed"), (true, 1, "display_mode = borderless")] {
        crate::settings::window_covers(whole);
        assert_eq!(extra::current(state().as_ref().unwrap(), row), shown);
        // (A thread of its own writes it.)
        let there = || std::fs::read_to_string(&file).unwrap_or_default().contains(line);
        let waited = |_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            there()
        };
        assert!(there() || (0..500).any(waited), "{}", kept());
    }
    // The pause menu's "Quit game" opens it with closing the game chosen; opened again it is as ever.
    for quits in [true, false] {
        menu::close(state().as_mut().unwrap());
        if quits {
            asks_to_quit();
        }
        menu::open_now(state().as_mut().unwrap());
        assert_eq!(look::quit_is_chosen(state().as_ref().unwrap()), quits);
    }
    // F7 and the game's own prompt switch the view: the row says so when the menu is opened after that.
    let view = option("first_person");
    for (shown, line) in [(Some(1), "first_person = on"), (Some(0), "first_person = off")] {
        menu::close(state().as_mut().unwrap());
        crate::settings::change_first_person();
        menu::open_now(state().as_mut().unwrap());
        assert_eq!(state().as_ref().unwrap().opts[view].wanted, shown);
        let waited = |_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            kept().contains(line)
        };
        assert!(kept().contains(line) || (0..500).any(waited), "{}", kept());
    }
    // Raw reflections do nothing without Ray Reconstruction, so they take it with them; off, they leave it.
    let [rr, raw] = ["ray_reconstruction", "rr_raw"].map(|key| extra::start(key).unwrap());
    let both = || [rr, raw].map(|row| extra::current(state().as_ref().unwrap(), row));
    assert_eq!(both(), [0, 0]);
    extra::pick(state().as_mut().unwrap(), raw, 1);
    assert_eq!(both(), [1, 1]);
    assert!(kept().contains("ray_reconstruction = on") && kept().contains("rr_raw = on"), "{}", kept());
    extra::pick(state().as_mut().unwrap(), raw, 0);
    assert_eq!(both(), [1, 0]);
    extra::pick(state().as_mut().unwrap(), rr, 0);
    assert_eq!(both(), [0, 0]);
    for (page, row, why) in look::dim_rows(state().as_ref().unwrap()) {
        println!("dim: {page} / {row}: {why}");
    }
    // The words for a changed view: there by themselves, gone at once and at the next start if the player wants none, and there again.
    let words = || [true, false].map(crate::settings::words_for_the_view);
    let notice = extra::start("view_notice").unwrap();
    assert!(base::ready::not_ready(state().as_ref().unwrap(), look::Item::Start(notice)).is_none());
    let menus = || std::fs::read_to_string(folder.join("menu_style.ini")).unwrap();
    for (key, picks) in [("ultrawide", ["enabled", "disabled"]), ("ultrawide_scale", ["80", "120"])] {
        let i = extra::start(key).unwrap();
        assert!(base::ready::start(key));
        for (j, value) in picks.into_iter().enumerate() {
            extra::set(state().as_mut().unwrap(), i, j + 1);
            assert_eq!(menu_value(&file, key).as_deref(), Some(value));
        }
        extra::set(state().as_mut().unwrap(), i, 0);
        assert_eq!(menu_value(&file, key), None);
        assert_eq!(menu_value(&file, "language").as_deref(), Some("en"));
    }
    base::begin::rows(&file);
    assert_eq!(words(), [Some("First person"), Some("Third person")]);
    extra::set(state().as_mut().unwrap(), notice, 1);
    assert!(words() == [None; 2] && menus().contains("view_notice = 0"), "{}", menus());
    crate::settings::say_the_view(true);
    base::begin::rows(&file);
    assert_eq!(words(), [None; 2]);
    extra::set(state().as_mut().unwrap(), notice, 0);
    assert!(words()[0].is_some());
    base::begin::rows(&file);
    assert!(words()[0].is_some());
    // The window that says the picture waits for shaders stays away if the player wants that, now and at the next start.
    let told = extra::start("building_notice").unwrap();
    assert!(base::ready::not_ready(state().as_ref().unwrap(), look::Item::Start(told)).is_none() && crate::panels::building::tells());
    extra::set(state().as_mut().unwrap(), told, 1);
    assert!(!crate::panels::building::tells() && menus().contains("building_notice = 0"), "{}", menus());
    crate::panels::building::tell(true);
    base::begin::rows(&file);
    assert!(!crate::panels::building::tells());
    extra::set(state().as_mut().unwrap(), told, 0);
    base::begin::rows(&file);
    assert!(crate::panels::building::tells());
    // F7 changes the view unless the player wants it left alone, now and at the next start.
    let switch = extra::start("view_key").unwrap();
    assert!(base::ready::not_ready(state().as_ref().unwrap(), look::Item::Start(switch)).is_none() && crate::settings::f7_counts());
    extra::set(state().as_mut().unwrap(), switch, 1);
    assert!(!crate::settings::f7_counts() && menus().contains("view_key = 0"), "{}", menus());
    crate::settings::let_f7(true);
    base::begin::rows(&file);
    assert!(!crate::settings::f7_counts());
    extra::set(state().as_mut().unwrap(), switch, 0);
    base::begin::rows(&file);
    assert!(crate::settings::f7_counts());
    // Keeping frame generation when the card's memory is full: off by default, live and persisted across starts.
    if std::env::var_os("XIAOHU_NATIVE_FG_KEEP_FULL").is_none() {
        let keep_fg = extra::start("fg_keep_full").unwrap();
        assert!(base::ready::not_ready(state().as_ref().unwrap(), look::Item::Start(keep_fg)).is_none());
        assert!(!crate::render::generate::is_kept_when_full());
        extra::set(state().as_mut().unwrap(), keep_fg, 1);
        assert!(crate::render::generate::is_kept_when_full() && menus().contains("fg_keep_full = 1"), "{}", menus());
        crate::render::generate::keep_when_full(false);
        base::begin::rows(&file);
        assert!(crate::render::generate::is_kept_when_full());
        extra::set(state().as_mut().unwrap(), keep_fg, 0);
        base::begin::rows(&file);
        assert!(!crate::render::generate::is_kept_when_full());
    }
    if std::env::var_os("XIAOHU_NATIVE_FG_ROOM").is_none() {
        let fg_room = extra::start("fg_room").unwrap();
        assert!(base::ready::not_ready(state().as_ref().unwrap(), look::Item::Start(fg_room)).is_none());
        assert!(!crate::render::generate::keeps_room());
        extra::set(state().as_mut().unwrap(), fg_room, 1);
        assert!(crate::render::generate::keeps_room() && menus().contains("fg_room = 1"), "{}", menus());
        crate::render::generate::keep_room(false);
        base::begin::rows(&file);
        assert!(crate::render::generate::keeps_room());
        extra::set(state().as_mut().unwrap(), fg_room, 0);
        base::begin::rows(&file);
        assert!(!crate::render::generate::keeps_room());
    }
    // "60 fps" and the two rows it takes with it: off by themselves, one line each in the menu's file, and no other row is written.
    if ["XIAOHU_NATIVE_FPS60", "XIAOHU_NATIVE_OPTIMISED"].iter().all(|v| std::env::var_os(v).is_none()) {
        for key in ["fps60", "optimised"] {
            let row = extra::start(key).unwrap();
            // ("60 fps" is for some cards alone, and says so on the others.)
            let works = base::ready::not_ready(state().as_ref().unwrap(), look::Item::Start(row)).is_none();
            assert_eq!(works, key != "fps60" || base::begin::sixty_fits(), "{key}");
            assert_eq!((extra::current(state().as_ref().unwrap(), row), extra::fixed(row)), (0, false), "{key}");
            let before = (menus(), kept());
            if key == "optimised" {
                extra::set(state().as_mut().unwrap(), row, 2);
                assert!(menus().contains("optimised = 2") && extra::current(state().as_ref().unwrap(), row) == 2);
            }
            extra::set(state().as_mut().unwrap(), row, 1);
            assert!(menus().contains(&format!("{key} = 1")) && kept() == before.1, "{}", menus());
            assert_eq!(extra::current(state().as_ref().unwrap(), row), 1, "{key}");
            // The menu says that it waits for the next start, and what this run has, until it is as it was.
            let label = extra::words(key, "label").to_owned();
            assert_eq!(extra::this_run(state().as_ref().unwrap(), row), Some(0), "{key}");
            assert_eq!(look::waiting_now(state().as_ref().unwrap()).contains(&label), works, "{key}");
            extra::set(state().as_mut().unwrap(), row, 0);
            assert!(!extra::waits(state().as_ref().unwrap(), row) && !look::waiting_now(state().as_ref().unwrap()).contains(&label), "{key}");
            // (On by itself on a player's PC, so an Off is written down, and Delete takes the line away again.)
            if key == "optimised" {
                assert!(menus().contains("optimised = 0"), "{}", menus());
                extra::clear(state().as_mut().unwrap(), row);
            }
            assert_eq!((menus(), kept()), before, "{key}");
        }
    }
    // "Reflex timing" is "More fps" by itself with NVIDIA's cards. Either choice is written down, and put back it has no line.
    if std::env::var_os(crate::render::reflex::TIMING).is_none() {
        let row = extra::start(base::begin::TIMING).unwrap();
        for (to, line) in [(0, "reflex_own_lead = 0"), (1, "reflex_own_lead = 1")] {
            extra::set(state().as_mut().unwrap(), row, to);
            assert!(menus().contains(line) && extra::current(state().as_ref().unwrap(), row) == to, "{}", menus());
        }
        assert!(extra::clear(state().as_mut().unwrap(), row) && !menus().contains("reflex_own_lead"), "{}", menus());
        assert_eq!(extra::STARTS[row].values[extra::current(state().as_ref().unwrap(), row)].0, by_itself(base::begin::TIMING));
    }
    // "More fps with ray tracing" keeps an Off that was chosen: "Faster ray tracing on NVIDIA" leaves it out then.
    if std::env::var_os("XIAOHU_NATIVE_RT_FASTER").is_none() {
        let row = extra::start("rt_faster").unwrap();
        for (to, line) in [(1, "rt_faster = 1"), (0, "rt_faster = 0")] {
            extra::set(state().as_mut().unwrap(), row, to);
            assert!(menus().contains(line), "{}", menus());
        }
        // Turned on behind such an Off, that row has all its parts; an Off behind it stays.
        let faster = extra::start("faster_rays").unwrap();
        extra::set(state().as_mut().unwrap(), faster, 1);
        assert!(menus().contains("faster_rays = 1") && !menus().contains("rt_faster"), "{}", menus());
        extra::set(state().as_mut().unwrap(), row, 0);
        assert!(menus().contains("faster_rays = 1") && menus().contains("rt_faster = 0"), "{}", menus());
        // An Off is written, too, for it may be on by itself; put back, neither has a line.
        extra::set(state().as_mut().unwrap(), faster, 0);
        assert!(menus().contains("faster_rays = 0") && extra::current(state().as_ref().unwrap(), faster) == 0, "{}", menus());
        for i in [row, faster] {
            assert!(extra::clear(state().as_mut().unwrap(), i));
        }
        assert!(!menus().contains("rt_faster") && !menus().contains("faster_rays"), "{}", menus());
        assert_eq!(extra::STARTS[faster].values[extra::current(state().as_ref().unwrap(), faster)].0, by_itself("faster_rays"));
    }
    for key in ["fps60", "extra_fps", "optimised", "reflex_own_lead", "second_queue", "rt_faster", "eight_gb", "sharp_at_speed", "far_detail", "crisp_shadows", "far_car_shadows", "more_shaders", "shorter_waits", "light_halves", "aniso", "recording_threads", "stream_budget", "texture_store", "mip_bias", "ray_tracing", "hdr", "rr_raw", "weather", "fg_backend", "ultrawide"] {
        assert!(extra::start(key).is_some() && extra::from_next_start(key), "{key} is read once, at the start");
    }
    for key in ["vignette", "lens_flare", "ray_reconstruction", "rr_preset", "water_light", "dlss_preset", "stretch", "sensitivity", "vibration_strength", "stats_fps", "fine_hair", "texture_nearest", "texture_near"] {
        assert!(extra::start(key).is_some() && !extra::from_next_start(key), "{key} counts at once");
    }
    for key in ["look.section.sun_shadows", "look.start.crisp_shadows.label", "look.start.crisp_shadows.about", "look.start.far_car_shadows.label", "look.start.far_car_shadows.about", "look.start.fine_hair.label", "look.start.fine_hair.about", "look.not_ready.fine_hair_card", "look.not_ready.fine_hair_dlss", "menu.choice.as_texture_quality", "look.start.texture_nearest.label", "look.start.texture_nearest.about", "look.start.texture_near.label", "look.start.texture_near.about", "look.start.eight_gb.label", "look.start.eight_gb.about", "look.start.sharp_at_speed.label", "look.start.sharp_at_speed.about", "look.start.far_detail.label", "look.start.far_detail.about", "look.start.rt_faster.label", "look.start.rt_faster.about", "look.start.fps60.label", "look.start.fps60.about", "look.start.optimised.about", "look.start.reflex_own_lead.about", "advice.fps60.card", "menu.choice.optimised_all", "menu.choice.optimised_small"] {
        assert!(i18n::lookup(key).is_some(), "{key}");
    }
    for key in ["advice.fg_memory.head", "look.value.timing_nvidia", "look.value.timing_more_fps", "look.start.reflex_own_lead.about", "advice.fg_memory.rests", "look.start.fg_keep_full.label", "look.start.fg_keep_full.about", "look.start.fg_room.label", "look.start.fg_room.about"] {
        assert!(i18n::lookup(key).is_some(), "{key}");
    }
    mine::checks(crowd);
    // The language of its texts is chosen in it, and kept.
    let language = option("language");
    let german = SETTINGS[language].choices.iter().position(|c| c.text == "de");
    menu::change(state().as_mut().unwrap(), language, german);
    assert_eq!(i18n::language(), "de");
    // (The pause menu's entries and what is said of achievements speak it too.)
    let entry = crate::achievements::text("achievements.pause_quit_entry");
    let label = crate::achievements::pause::quit_label();
    assert_eq!((entry.as_str(), label.as_str()), ("Spiel beenden", "Spiel beenden"));
    assert!(std::fs::read_to_string(folder.join("menu_style.ini")).unwrap().contains("language = de"));
    let english = SETTINGS[language].choices.iter().position(|c| c.text == "en");
    menu::change(state().as_mut().unwrap(), language, english);
    assert_ne!(crate::achievements::text("achievements.pause_quit_entry"), "Spiel beenden");
    assert_ne!(crate::achievements::pause::quit_label(), "Spiel beenden");

    assert!(!press(TOGGLE) && !menu_open() && overlay::painted((output[0], output[1])).is_none());
    // (That the menu is closed is known to the window too.)
    key(0x21, false);
    assert!(!crate::panels::open());
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn crisp_shadows_row_is_ready_defaults_off_and_localized_in_all_twelve_locales() {
    let i = extra::start("crisp_shadows").expect("crisp_shadows row");
    let row = &extra::STARTS[i];
    assert_eq!((row.first, row.values[0].0, row.values[1].0), (Some(crate::engine::crisp_shadows::SWITCH), "0", "1"));
    assert!(extra::from_next_start(row.key));
    assert!(base::begin::has(row.key) && base::ready::start(row.key));
    let locales_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../locales");
    let mut count = 0usize;
    for entry in std::fs::read_dir(&locales_dir).expect("locales dir").flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("locale json");
        for key in ["\"look.section.sun_shadows\"", "\"look.start.crisp_shadows.label\"", "\"look.start.crisp_shadows.about\""] {
            assert!(text.contains(key), "{} missing {key}", path.display());
        }
        count += 1;
    }
    assert_eq!(count, 12, "expected all 12 locale files");
}

/// "Film grain": a row of Screen effects, On by itself as the game has it, read once at the start, and worded in every language.
#[test]
fn film_grain_row_is_ready_on_by_itself_and_localized_in_all_twelve_locales() {
    let i = extra::start("film_grain").expect("film_grain row");
    let row = &extra::STARTS[i];
    // (The first value is what the row is by itself: On.)
    assert_eq!((row.first, row.values[0].0, row.values[1].0), (Some("XIAOHU_NATIVE_NO_FILM_GRAIN"), "1", "0"));
    assert_eq!(row.first, Some(extra::FILM_GRAIN));
    assert!(extra::from_next_start(row.key));
    assert!(base::begin::has(row.key) && base::ready::start(row.key));
    // What a switch set outside shows in the row: its 1 is the row's Off, anything else the row's On.
    assert_eq!([extra::shown_of(row, Some("1"), 0), extra::shown_of(row, Some("0"), 1), extra::shown_of(row, None, 1)], [1, 0, 1]);
    let locales_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../locales");
    let mut count = 0usize;
    for entry in std::fs::read_dir(&locales_dir).expect("locales dir").flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("locale json");
        for key in ["\"look.start.film_grain.label\"", "\"look.start.film_grain.about\""] {
            assert!(text.contains(key), "{} missing {key}", path.display());
        }
        count += 1;
    }
    assert_eq!(count, 12, "expected all 12 locale files");
}

/// "Smoother skies (beta)": a row of Screen effects, Off by itself, read once at the start, and worded in every language.
#[test]
fn deband_row_is_ready_defaults_off_and_localized_in_all_twelve_locales() {
    let i = extra::start("deband").expect("deband row");
    let row = &extra::STARTS[i];
    assert_eq!((row.first, row.values[0].0, row.values[1].0), (Some("XIAOHU_NATIVE_DEBAND"), "0", "1"));
    assert!(extra::from_next_start(row.key));
    assert!(base::begin::has(row.key) && base::ready::start(row.key));
    assert_eq!([extra::shown_of(row, Some("1"), 0), extra::shown_of(row, Some("on"), 0), extra::shown_of(row, Some("0"), 1), extra::shown_of(row, None, 0)], [1, 1, 0, 0]);
    let locales_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../locales");
    let mut count = 0usize;
    for entry in std::fs::read_dir(&locales_dir).expect("locales dir").flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("locale json");
        for key in ["\"look.start.deband.label\"", "\"look.start.deband.about\""] {
            assert!(text.contains(key), "{} missing {key}", path.display());
        }
        count += 1;
    }
    assert_eq!(count, 12, "expected all 12 locale files");
}

/// "Shadows under far cars": a row of Sun shadows, Off by itself, read once at the start, and worded in every language.
#[test]
fn far_car_shadows_row_is_ready_defaults_off_and_localized_in_all_twelve_locales() {
    let i = extra::start("far_car_shadows").expect("far_car_shadows row");
    let row = &extra::STARTS[i];
    assert_eq!((row.first, row.values[0].0, row.values[1].0), (Some(crate::engine::mends::FAR_CAR_SHADOWS), "0", "1"));
    assert!(extra::from_next_start(row.key));
    assert!(base::begin::has(row.key) && base::ready::start(row.key));
    assert_eq!([extra::shown_of(row, Some("1"), 0), extra::shown_of(row, Some("on"), 0), extra::shown_of(row, Some("0"), 1), extra::shown_of(row, None, 0)], [1, 1, 0, 0]);
    let locales_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../locales");
    let mut count = 0usize;
    for entry in std::fs::read_dir(&locales_dir).expect("locales dir").flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("locale json");
        for key in ["\"look.start.far_car_shadows.label\"", "\"look.start.far_car_shadows.about\""] {
            assert!(text.contains(key), "{} missing {key}", path.display());
        }
        count += 1;
    }
    assert_eq!(count, 12, "expected all 12 locale files");
}

/// "Fly planes and helicopters with": a live row of Vehicle, Numpad by default, and worded in every language.
#[test]
fn fly_keys_row_is_ready_defaults_to_numpad_and_localized_in_all_twelve_locales() {
    let i = extra::start("fly_keys").expect("fly_keys row");
    let row = &extra::STARTS[i];
    assert_eq!((row.store, row.first, row.values[0].0, row.values[1].0), (extra::Store::Controls, None, "numpad", "arrows"));
    assert!(!extra::from_next_start(row.key));
    assert_eq!(base::ready::start(row.key), xiaohu_native_input::truekeys::on());
    let locales_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../locales");
    let mut count = 0usize;
    for entry in std::fs::read_dir(&locales_dir).expect("locales dir").flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("locale json");
        for key in [
            "\"look.not_ready.fly_keys_native\"",
            "\"look.start.fly_keys.label\"",
            "\"look.start.fly_keys.about\"",
            "\"look.start.fly_keys.numpad\"",
            "\"look.start.fly_keys.arrows\"",
        ] {
            assert!(text.contains(key), "{} missing {key}", path.display());
        }
        count += 1;
    }
    assert_eq!(count, 12, "expected all 12 locale files");
}

/// "Finer hair": a live row of Detail on Picture, On by default, dimmed off NVIDIA or without DLSS, and worded in every language.
#[test]
fn fine_hair_row_is_live_defaults_on_and_localized_in_all_twelve_locales() {
    let i = extra::start("fine_hair").expect("fine_hair row");
    let row = &extra::STARTS[i];
    assert_eq!((row.first, row.values[0].0, row.values[1].0), (Some("XIAOHU_NATIVE_FINE_HAIR"), "1", "0"));
    assert!(!extra::from_next_start(row.key));
    assert!(base::at_once::is(row.key));
    assert_eq!(base::ready::start(row.key), base::begin::nvidia_draws() && crate::render::upscaler::is_dlss());
    assert_eq!([extra::shown_of(row, Some("1"), 1), extra::shown_of(row, Some("on"), 1), extra::shown_of(row, Some("0"), 0), extra::shown_of(row, Some("off"), 0), extra::shown_of(row, None, 0)], [0, 0, 1, 1, 0]);
    let locales_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../locales");
    let mut count = 0usize;
    for entry in std::fs::read_dir(&locales_dir).expect("locales dir").flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("locale json");
        for key in [
            "\"look.start.fine_hair.label\"",
            "\"look.start.fine_hair.about\"",
            "\"look.not_ready.fine_hair_card\"",
            "\"look.not_ready.fine_hair_dlss\"",
        ] {
            assert!(text.contains(key), "{} missing {key}", path.display());
        }
        count += 1;
    }
    assert_eq!(count, 12, "expected all 12 locale files");
}

#[test]
fn a_small_card_starts_as_the_smaller_console_unless_the_player_chose() {
    let of = |kept: Option<&str>, mib: u64| console_of(kept.map(str::to_owned), mib << 20);
    // (8 GB as Windows says it, a little less, and 6.)
    for small in [8192, 7957, 6144] {
        assert_eq!(of(None, small).as_deref(), Some("series-s"));
        assert_eq!(of(Some("series-x"), small).as_deref(), Some("series-x"));
    }
    assert_eq!(of(None, 10240), None);
    assert_eq!(of(None, 0), None);
    assert_eq!(of(Some("series-s"), 24576).as_deref(), Some("series-s"));
}

/// "Nearest textures" and "Near textures": live rows right below Texture quality, defaulting to "As Texture quality", and worded in all 12 locales.
#[test]
fn texture_nearest_and_near_rows_are_live_default_to_as_texture_quality_and_localized_in_all_twelve_locales() {
    for (key, switch) in [
        ("texture_nearest", crate::engine::TEXTURE_NEAREST_SWITCH),
        ("texture_near", crate::engine::TEXTURE_NEAR_SWITCH),
    ] {
        let i = extra::start(key).unwrap_or_else(|| panic!("{key} row"));
        let row = &extra::STARTS[i];
        assert_eq!(row.first, Some(switch));
        assert_eq!(row.values.iter().map(|&(v, _)| v).collect::<Vec<_>>(), ["", "0", "1", "2"]);
        assert!(!extra::from_next_start(row.key));
        assert!(base::at_once::is(row.key) && base::ready::start(row.key));
        assert_eq!(
            [
                extra::shown_of(row, Some(""), 2),
                extra::shown_of(row, Some("full"), 0),
                extra::shown_of(row, Some("1 level down"), 0),
                extra::shown_of(row, Some("2"), 0),
                extra::shown_of(row, None, 0),
            ],
            [0, 1, 2, 3, 0]
        );
    }
    let locales_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../locales");
    let mut count = 0usize;
    for entry in std::fs::read_dir(&locales_dir).expect("locales dir").flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("locale json");
        for key in [
            "\"menu.choice.as_texture_quality\"",
            "\"look.start.texture_nearest.label\"",
            "\"look.start.texture_nearest.about\"",
            "\"look.start.texture_near.label\"",
            "\"look.start.texture_near.about\"",
        ] {
            assert!(text.contains(key), "{} missing {key}", path.display());
        }
        count += 1;
    }
    assert_eq!(count, 12, "expected all 12 locale files");
}
