//! Exercise the real CLI and read back the bytes written to disk.
#![cfg(feature = "cli")]

mod common;

use std::fs;
use std::process::{Command, Output, Stdio};

use common::{encode_q100_444_jpeg, make_exif_orientation, make_issue2_synthetic_rgb};
use serde_json::Value;
use tempfile::{TempDir, tempdir};

fn command(dir: &TempDir, args: &[&str]) -> Command {
    let mut cli = Command::new(env!("CARGO_BIN_EXE_smol-img"));
    cli.current_dir(dir).arg("melt").args(args);
    cli
}

fn melt(dir: &TempDir, args: &[&str]) -> Output {
    command(dir, args).output().unwrap()
}

fn success(output: Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn write_png(dir: &TempDir, name: &str, rgb: [u8; 3]) {
    let path = dir.path().join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    image::RgbImage::from_pixel(64, 64, image::Rgb(rgb))
        .save_with_format(path, image::ImageFormat::Png)
        .unwrap();
}

#[test]
fn duplicate_basenames_fail_before_any_output_even_with_overwrite() {
    let tmp = tempdir().unwrap();
    write_png(&tmp, "other.png", [0, 255, 0]);
    write_png(&tmp, "a/same.png", [255, 0, 0]);
    write_png(&tmp, "b/same.png", [0, 0, 255]);
    for overwrite in [false, true] {
        let mut args = vec![
            "other.png",
            "a/same.png",
            "b/same.png",
            "--out-dir",
            "flat",
            "--json",
        ];
        if overwrite {
            args.push("--overwrite");
        }
        let output = melt(&tmp, &args);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("collision"));
        assert!(!tmp.path().join("flat/same.png").exists());
        assert!(!tmp.path().join("flat/other.png").exists());
    }
}

#[test]
fn concurrent_invocations_cannot_silently_overwrite_each_other() {
    let tmp = tempdir().unwrap();
    write_png(&tmp, "a/same.png", [255, 0, 0]);
    write_png(&tmp, "b/same.png", [0, 0, 255]);
    let writers = ["a/same.png", "b/same.png"].map(|input| {
        command(&tmp, &[input, "--out-dir", "out"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    });
    let [red, blue] = writers.map(|child| child.wait_with_output().unwrap().status.success());
    assert_ne!(red, blue, "exactly one writer should succeed");
    let out = tmp.path().join("out");
    assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
    let image = image::open(out.join("same.png")).unwrap().to_rgb8();
    let expected = if red { [255, 0, 0] } else { [0, 0, 255] };
    assert_eq!(image.get_pixel(0, 0).0, expected);
}

#[test]
fn directory_inputs_preserve_relative_paths_and_contents() {
    let tmp = tempdir().unwrap();
    write_png(&tmp, "src/a/same.png", [255, 0, 0]);
    write_png(&tmp, "src/b/same.png", [0, 0, 255]);
    let stdout = success(melt(&tmp, &["src", "--out-dir", "out", "--json"]));
    let records: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(records.len(), 2);
    assert_ne!(records[0]["output"], records[1]["output"]);
    for (name, rgb) in [("a", [255, 0, 0]), ("b", [0, 0, 255])] {
        let image = image::open(tmp.path().join(format!("out/{name}/same.png"))).unwrap();
        assert_eq!(image.to_rgb8().get_pixel(0, 0).0, rgb);
    }
}

#[test]
fn existing_files_require_explicit_overwrite() {
    let tmp = tempdir().unwrap();
    write_png(&tmp, "hero.png", [255, 0, 0]);
    fs::create_dir(tmp.path().join("out")).unwrap();
    let existing = tmp.path().join("out/hero.png");
    fs::write(&existing, b"sentinel").unwrap();
    let output = melt(&tmp, &["hero.png", "--out-dir", "out"]);
    assert!(!output.status.success());
    assert_eq!(fs::read(&existing).unwrap(), b"sentinel");

    success(melt(&tmp, &["hero.png", "--out-dir", "out", "--overwrite"]));
    assert_eq!(
        image::open(&existing).unwrap().to_rgb8().get_pixel(0, 0).0,
        [255, 0, 0]
    );
}

#[test]
fn default_text_output_truncates_at_unicode_boundaries_only() {
    let tmp = tempdir().unwrap();
    for (name, expected) in [
        (
            format!("{}x.png", "α".repeat(15)),
            format!("{}x.png", "α".repeat(15)),
        ),
        (
            format!("{}x.png", "α".repeat(30)),
            format!("...{}x.png", "α".repeat(19)),
        ),
        (
            format!("{}.png", "🦀".repeat(30)),
            format!("...{}.png", "🦀".repeat(20)),
        ),
    ] {
        write_png(&tmp, &name, [255, 0, 0]);
        let stdout = success(melt(&tmp, &[&name, "--out-dir", "unicode-out"]));
        assert!(stdout.contains(&expected), "{stdout}");
        assert!(tmp.path().join("unicode-out").join(name).is_file());
    }
}

#[test]
fn converted_or_mislabeled_files_cannot_collide() {
    let tmp = tempdir().unwrap();
    write_png(&tmp, "same.png", [255, 0, 0]);
    fs::write(
        tmp.path().join("same.jpg"),
        encode_q100_444_jpeg(&[128; 64 * 64 * 3], 64, 64, None),
    )
    .unwrap();
    let output = melt(
        &tmp,
        &[
            "same.png",
            "same.jpg",
            "--format",
            "webp",
            "--out-dir",
            "out",
        ],
    );
    assert!(!output.status.success());
    assert!(!tmp.path().join("out/same.webp").exists());

    write_png(&tmp, "same.jpg", [0, 0, 255]);
    let output = melt(&tmp, &["same.png", "same.jpg", "--out-dir", "out"]);
    assert!(!output.status.success());
    assert!(!tmp.path().join("out/same.png").exists());
}

#[test]
fn overwrite_cannot_replace_another_input_before_it_is_read() {
    let tmp = tempdir().unwrap();
    write_png(&tmp, "a.png", [255, 0, 0]);
    write_png(&tmp, "a.smol.png", [0, 0, 255]);
    let original = fs::read(tmp.path().join("a.smol.png")).unwrap();
    let output = melt(&tmp, &["a.png", "a.smol.png", "--overwrite"]);
    assert!(!output.status.success());
    assert_eq!(fs::read(tmp.path().join("a.smol.png")).unwrap(), original);
    assert!(!tmp.path().join("a.smol.smol.png").exists());
}

#[test]
fn lossless_and_unattainable_thresholds_preserve_jpeg_bytes() {
    let tmp = tempdir().unwrap();
    let rgb = make_issue2_synthetic_rgb(320, 200);
    let input = encode_q100_444_jpeg(&rgb, 320, 200, None);
    fs::write(tmp.path().join("synthetic.jpg"), &input).unwrap();
    for (dir, options) in [
        ("lossless", &["--preset", "lossless"][..]),
        (
            "custom",
            &["--min-ssim2", "99.9", "--max-butteraugli", "0.01"][..],
        ),
    ] {
        let mut args = vec!["synthetic.jpg", "--json", "--out-dir", dir];
        args.extend_from_slice(options);
        let stdout = success(melt(&tmp, &args));
        let records: Vec<Value> = serde_json::from_str(&stdout).unwrap();
        assert_eq!(records[0]["result"]["kept_original"], true);
        assert!(fs::read(tmp.path().join(dir).join("synthetic.jpg")).unwrap() == input);
    }
}

#[test]
fn in_place_jpeg_normalizes_orientation_without_renaming_jpeg_extension() {
    let tmp = tempdir().unwrap();
    let rgb = make_issue2_synthetic_rgb(320, 200);
    let input = encode_q100_444_jpeg(&rgb, 320, 200, Some(make_exif_orientation(6)));
    let path = tmp.path().join("oriented.jpeg");
    fs::write(&path, input).unwrap();
    let stdout = success(melt(&tmp, &["oriented.jpeg", "--in-place", "--json"]));
    let records: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(records[0]["result"]["width"], 200);
    assert_eq!(records[0]["result"]["height"], 320);
    assert_eq!(image::image_dimensions(path).unwrap(), (200, 320));
    assert!(!tmp.path().join("oriented.jpg").exists());
}

#[test]
fn unsupported_conversion_reports_error_and_writes_nothing() {
    let tmp = tempdir().unwrap();
    write_png(&tmp, "hero.png", [255, 0, 0]);
    for json in [true, false] {
        let mut args = vec!["hero.png", "--format", "jpeg", "--preset", "lossless"];
        if json {
            args.push("--json");
        }
        let output = melt(&tmp, &args);
        assert!(!output.status.success());
        if json {
            let records: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
            assert!(records[0]["error"].as_str().unwrap().contains("Lossless"));
        }
        assert!(!tmp.path().join("hero.smol.jpg").exists());
    }
}
