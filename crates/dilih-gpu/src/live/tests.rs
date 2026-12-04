use super::segment::{self, Segment, Window};
use super::*;

#[test]
fn texts_are_read_as_their_variables_were() {
    assert_eq!(
        [
            one(None),
            one(Some("1")),
            one(Some(" 1 ")),
            one(Some("0")),
            one(Some("2"))
        ],
        [0, 1, 1, 0, 0]
    );
    assert_eq!(
        [
            set_not_zero(None),
            set_not_zero(Some("0")),
            set_not_zero(Some("1")),
            set_not_zero(Some("yes"))
        ],
        [0, 0, 1, 1]
    );
    assert_eq!(
        [
            unless_zero(None),
            unless_zero(Some("0")),
            unless_zero(Some("1"))
        ],
        [1, 0, 1]
    );
    assert_eq!(
        [number(None), number(Some(" 4")), number(Some("x"))],
        [0, 4, 0]
    );
}

#[test]
fn names_are_their_variables() {
    assert_eq!(canonical("DILIH_TAKE_BLOCKS"), "DILIH_TAKE_BLOCKS");
    assert_eq!(canonical("take_blocks"), "DILIH_TAKE_BLOCKS");
    assert_eq!(canonical("VICTORY_ASK_FIRST"), "DILIH_ASK_FIRST");
}

#[test]
fn lines_are_switches_labels_and_marks() {
    let set = |n: &str, v: Option<&str>| Command::Set(n.into(), v.map(str::to_string));
    assert_eq!(
        parse_line("DILIH_TAKE_BLOCKS=1").0,
        vec![set("DILIH_TAKE_BLOCKS", Some("1"))]
    );
    assert_eq!(
        parse_line("\u{feff}LABEL=r1.A  TAKE_BLOCKS=verify;ASK_FIRST=0 # comment X=1").0,
        vec![
            Command::Label("r1.A".into()),
            set("DILIH_TAKE_BLOCKS", Some("verify")),
            set("DILIH_ASK_FIRST", Some("0"))
        ]
    );
    assert_eq!(
        parse_line("DILIH_DSTORAGE_PRIORITY=").0,
        vec![set("DILIH_DSTORAGE_PRIORITY", None)]
    );
    assert_eq!(parse_line("MARK").0, vec![Command::Mark(None)]);
    assert_eq!(
        parse_line("mark=r2.B").0,
        vec![Command::Mark(Some("r2.B".into()))]
    );
    let (commands, bad) = parse_line("  ");
    assert!(commands.is_empty() && bad.is_empty());
    let (commands, bad) = parse_line("A=1 nonsense =3 B-C=1");
    assert_eq!(commands, vec![set("DILIH_A", Some("1"))]);
    assert_eq!(
        bad,
        vec!["nonsense".to_string(), "=3".into(), "B-C=1".into()]
    );
}

#[test]
fn a_relative_file_lies_beside_the_press_file() {
    let press = PathBuf::from("/runs/r1/input.txt");
    assert_eq!(
        resolve("live.txt", Some(&press)),
        PathBuf::from("/runs/r1/live.txt")
    );
    assert_eq!(resolve("live.txt", None), PathBuf::from("live.txt"));
    let absolute = std::env::temp_dir().join("live.txt");
    assert_eq!(resolve(absolute.to_str().unwrap(), Some(&press)), absolute);
}

#[test]
fn only_whole_lines_are_read_and_a_new_file_is_read_from_its_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.txt");
    let mut reader = Reader {
        path: path.clone(),
        offset: 0,
    };
    assert_eq!(reader.read(), "");
    std::fs::write(&path, "A=1\nB=").unwrap();
    assert_eq!(reader.read(), "A=1\n");
    assert_eq!(reader.read(), "");
    std::fs::write(&path, "A=1\nB=2\n").unwrap();
    assert_eq!(reader.read(), "B=2\n");
    std::fs::write(&path, "C=3\n").unwrap();
    assert_eq!(reader.read(), "C=3\n");
}

static TEST_FLAG: Switch = Switch::new("DILIH_LIVE_TEST_FLAG", unless_zero);
static TEST_LATER: Switch = Switch::new("DILIH_LIVE_TEST_LATER", number);
static TEST_FLIPPED: Switch = Switch::new("DILIH_LIVE_TEST_FLIPPED", one);

#[test]
fn a_switch_starts_from_its_variable_and_changes_when_told() {
    // (No variable: its default.)
    assert!(TEST_FLAG.on());
    assert_eq!(
        apply(&mut registry(), "DILIH_LIVE_TEST_FLAG", Some("0")),
        Some("DILIH_LIVE_TEST_FLAG".into())
    );
    assert!(!TEST_FLAG.on());
    assert_eq!(
        apply(&mut registry(), "DILIH_LIVE_TEST_FLAG", Some("0")),
        None
    );
    assert_eq!(
        apply(&mut registry(), "DILIH_LIVE_TEST_FLAG", None),
        Some("DILIH_LIVE_TEST_FLAG".into())
    );
    assert!(TEST_FLAG.on());
}

#[test]
fn a_switch_named_before_its_first_read_takes_the_files_value() {
    assert_eq!(
        apply(&mut registry(), "DILIH_LIVE_TEST_LATER", Some("7")),
        None
    );
    assert_eq!(TEST_LATER.get(), 7);
    assert_eq!(
        registry()
            .shown
            .get("DILIH_LIVE_TEST_LATER")
            .map(String::as_str),
        Some("7")
    );
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[test]
fn frame_times_are_summed_up() {
    let f = segment::summarize(&mut []);
    assert_eq!(f.count, 0);
    let mut ms: Vec<f32> = (1..=100).map(|n| n as f32).collect();
    ms.reverse();
    ms[0] = 250.0; // was 100
    ms[1] = 150.0; // was 99
    let f = segment::summarize(&mut ms);
    assert_eq!(
        (
            f.count, f.median, f.p90, f.p99, f.worst, f.over50, f.over100, f.over200
        ),
        (100, 50.0, 90.0, 150.0, 250.0, 50, 2, 1)
    );
    assert!((f.mean - (5050.0 - 199.0 + 400.0) / 100.0).abs() < 1e-9);
    assert!((f.seconds - 5.251).abs() < 1e-9);
    // One frame: it is every figure.
    let f = segment::summarize(&mut [40.0]);
    assert_eq!((f.median, f.p90, f.p99, f.worst), (40.0, 40.0, 40.0, 40.0));
}

#[test]
fn the_settling_and_seconds_across_a_change_are_left_out() {
    let t0 = Instant::now();
    let mut s = Segment::new(3, t0, ms(2000));
    // Frames every 50 ms for 5 s: those that began before 2 s left out.
    for k in 1..=100 {
        s.frame(t0 + ms(50 * k));
    }
    let w = |frames, cpu| Window {
        frames,
        preparing: 10.0,
        copies: 2.0,
        draws: 100.0,
        cpu_ms: Some(cpu),
        submit: Some((frames, 30.0, 5.0)),
    };
    // A second that began in the settling is not counted.
    s.window(t0 + ms(1500), w(20.0, 999.0));
    s.window(t0 + ms(2500), w(20.0, 400.0));
    s.window(
        t0 + ms(3500),
        Window {
            preparing: 20.0,
            submit: None,
            ..w(20.0, 600.0)
        },
    );
    let r = s.close(t0 + ms(5000));
    assert_eq!(r.number, 3);
    assert_eq!(r.frames.count, 60);
    assert!((r.frames.mean - 50.0).abs() < 0.01);
    assert!((r.seconds - 5.0).abs() < 1e-9 && (r.settle - 2.0).abs() < 1e-9);
    assert_eq!(r.windows, 2);
    assert_eq!(r.preparing, Some(15.0));
    assert_eq!(r.copies, Some(2.0));
    assert_eq!(r.draws, Some(100.0));
    assert_eq!(r.cpu, Some(25.0)); // 1000 ms over 40 frames
    assert_eq!((r.busy, r.stood), (Some(30.0), Some(5.0)));
    let line = segment::line(&r, "r1.A", "DILIH_X=1");
    assert!(line.starts_with(
        "live segment 3 r1.A [DILIH_X=1]: secs 5.0, measured 3.0, frames 60, mean 50.0, median 50.0"
    ));
    assert!(line.contains(
        "busy 30.0, stood 5.0, preparing 15.0, copies 2.0, cpu 25.0, draws 100, windows 2"
    ));
}

#[test]
fn a_segment_without_seconds_says_so() {
    let t0 = Instant::now();
    let mut s = Segment::new(0, t0, Duration::ZERO);
    s.frame(t0 + ms(30));
    let r = s.close(t0 + ms(40));
    assert_eq!(r.frames.count, 1);
    let line = segment::line(&r, "", "");
    assert!(
        line.contains("busy -, stood -, preparing -, copies -, cpu -, draws -, windows 0"),
        "{line}"
    );
    assert!(line.starts_with("live segment 0 - []:"));
}

#[test]
fn a_change_ends_the_segment_and_applies_the_lines_together() {
    let t0 = Instant::now();
    let mut state = State {
        segment: Segment::new(0, t0, Duration::ZERO),
        label: "-".into(),
        submit: None,
        cpu_ms: None,
    };
    state.segment.frame(t0 + ms(40));
    let commands = parse_line("LABEL=r1.B DILIH_LIVE_TEST_FLIPPED=1").0;
    assert!(!TEST_FLIPPED.on());
    let changed = flip(&mut state, &commands, t0 + ms(40), ms(2000));
    assert_eq!(changed, vec!["DILIH_LIVE_TEST_FLIPPED".to_string()]);
    assert!(TEST_FLIPPED.on());
    assert_eq!(state.label, "r1.B");
    // The next segment: number 1, settling 2 s; a mark starts one without.
    state.segment.frame(t0 + ms(80));
    let changed = flip(
        &mut state,
        &parse_line("MARK=r1.C").0,
        t0 + ms(100),
        ms(2000),
    );
    assert!(changed.is_empty());
    assert_eq!(state.label, "r1.C");
    state.segment.frame(t0 + ms(140));
    let r = state.segment.close(t0 + ms(150));
    assert_eq!((r.number, r.settle, r.frames.count), (2, 0.0, 1));
}
