//! ventoy-openwrt (Rust edition): helper for the Ventoy OpenWrt plugin,
//! which lets Ventoy boot an OpenWrt `.img` file.  Re-implements the
//! three shell scripts from ventoy/OpenWrtPlugin (GPL-3.0):
//!   * `pack.sh`    -> `pack`        (tar -cJf ventoy_openwrt.xz)
//!   * `newver.sh`  -> `newver`      (extract dm-mod.ko/dax.ko from
//!                                    kmod-dm/kmod-dax .ipk packages of a
//!                                    new OpenWrt release into the tree,
//!                                    then pack)
//!   * `ventoy_openwrt_squashfs.sh` -> `squashfs-fix` / `inspect`
//!                                    (pad a combined-squashfs image so
//!                                    partition 2 fits inside the file)
//! Improvements over the scripts: no unquoted-variable word splitting,
//! the .ipk files are kept unless `--delete-ipk` is given, `--dry-run`
//! for squashfs-fix, and truncated images are rejected instead of
//! being read out of bounds.  Requires system `tar` (+ `xz`) for
//! pack/newver and `gzip` for `.img.gz` input, like upstream.

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{exit, Command};

const VERSION: &str = "0.1.0";

fn usage() -> &'static str {
    "ventoy-openwrt 0.1.0 (Rust edition) — Ventoy OpenWrt plugin helper\n\
     \n\
     USAGE:\n\
     \x20 ventoy-openwrt pack [TREE_DIR] [-o ventoy_openwrt.xz] [--force]\n\
     \x20 ventoy-openwrt newver [--tree ventoy_openwrt] [-o ventoy_openwrt.xz]\n\
     \x20                       [--delete-ipk] Kmod.ipk [more.ipk ...]\n\
     \x20 ventoy-openwrt squashfs-fix [--dry-run] openwrt-...-combined-squashfs.img[.gz]\n\
     \x20 ventoy-openwrt inspect openwrt-...-combined-squashfs.img\n\
     \x20 ventoy-openwrt --help | --version\n\
     \n\
     newver: download kmod-dax_*.ipk and kmod-dm_*.ipk for the new\n\
     OpenWrt release (see ventoy.net/en/doc_openwrt.html), unpack the\n\
     current ventoy_openwrt.xz next to them, then run newver on the\n\
     .ipk files.  Modules land in TREE/<kernel-version>/<64|generic|legacy>/.\n"
}

fn err_exit(msg: &str) -> ! {
    eprintln!("error: {msg}");
    exit(1)
}

fn run(cmd: &str, args: &[&str]) -> Result<(), String> {
    let status = Command::new(cmd)
        .args(args)
        .status()
        .map_err(|e| format!("cannot run {cmd} (is it installed?): {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{cmd} failed with status {status}"))
    }
}

fn pack(tree: &Path, out: &Path, force: bool) -> Result<String, String> {
    if !tree.is_dir() {
        return Err(format!("tree {} is not a directory", tree.display()));
    }
    if out.exists() && !force {
        return Err(format!("{} already exists (use --force)", out.display()));
    }
    let parent = match tree.parent() { Some(p) if !p.as_os_str().is_empty() => p, _ => Path::new(".") };
    let name = tree
        .file_name()
        .ok_or_else(|| format!("bad tree path {}", tree.display()))?
        .to_string_lossy()
        .into_owned();
    let out_abs = if out.is_absolute() {
        out.to_path_buf()
    } else {
        env::current_dir()
            .map_err(|e| e.to_string())?
            .join(out)
    };
    // Upstream: tar -cJf ventoy_openwrt.xz ventoy_openwrt/
    run(
        "tar",
        &[
            "-cJf",
            &out_abs.to_string_lossy(),
            "-C",
            &parent.to_string_lossy(),
            &name,
        ],
    )?;
    let size = fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    Ok(format!(
        "packed {}/ into {} ({size} bytes)\n======== SUCCESS =============",
        tree.display(),
        out.display()
    ))
}

fn machine_of(ipk_name: &str) -> &'static str {
    if ipk_name.contains("x86_64") {
        "64"
    } else if ipk_name.contains("i386_pentium4") {
        "generic"
    } else {
        "legacy"
    }
}

fn newver(
    tree: &Path,
    out: &Path,
    delete_ipk: bool,
    ipks: &[PathBuf],
) -> Result<String, String> {
    if ipks.is_empty() {
        return Err("newver needs at least one .ipk file".into());
    }
    fs::create_dir_all(tree)
        .map_err(|e| format!("cannot create {}: {e}", tree.display()))?;
    let mut report = String::new();
    for ipk in ipks {
        let name = ipk
            .file_name()
            .ok_or_else(|| format!("bad ipk path {}", ipk.display()))?
            .to_string_lossy()
            .into_owned();
        if !name.ends_with(".ipk") {
            return Err(format!("{name} does not end with .ipk"));
        }
        // Fresh, exclusively-created temp dir: never delete or reuse a
        // pre-existing path (symlink pre-planting), and extract the
        // untrusted .ipk only inside it.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = env::temp_dir().join(format!(
            "ventoy-openwrt-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir(&tmp).map_err(|e| format!("cannot create {}: {e}", tmp.display()))?;
        let result = (|| -> Result<String, String> {
            // An .ipk is a gzipped tar holding data.tar.gz (older ipks
            // may hold data.tar.xz / data.tar.zst; upstream only knew gz).
            run(
                "tar",
                &[
                    "-xzf",
                    &ipk.to_string_lossy(),
                    "-C",
                    &tmp.to_string_lossy(),
                    "--no-same-owner",
                    "--no-same-permissions",
                ],
            )?;
            let data_tar = ["data.tar.gz", "data.tar.xz", "data.tar.zst", "data.tar"]
                .iter()
                .map(|n| tmp.join(n))
                .find(|p| p.is_file())
                .ok_or_else(|| format!("{name}: no data.tar.* inside the .ipk"))?;
            run(
                "tar",
                &[
                    "-xf",
                    &data_tar.to_string_lossy(),
                    "-C",
                    &tmp.to_string_lossy(),
                    "--no-same-owner",
                    "--no-same-permissions",
                ],
            )?;
            let modules = tmp.join("lib/modules");
            let mut kvers: Vec<String> = fs::read_dir(&modules)
                .map_err(|_| format!("{name}: no lib/modules/ inside the .ipk"))?
                .filter_map(|r| r.ok())
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            kvers.sort();
            if kvers.len() != 1 {
                return Err(format!(
                    "{name}: expected exactly one kernel version under lib/modules, found {}",
                    kvers.len()
                ));
            }
            let kv = &kvers[0];
            let machine = machine_of(&name);
            let dest = tree.join(kv).join(machine);
            fs::create_dir_all(&dest)
                .map_err(|e| format!("cannot create {}: {e}", dest.display()))?;
            let mut copied = Vec::new();
            for ko in ["dm-mod.ko", "dax.ko"] {
                let src = modules.join(kv).join(ko);
                if src.is_file() {
                    fs::copy(&src, dest.join(ko)).map_err(|e| {
                        format!("cannot copy {}: {e}", src.display())
                    })?;
                    copied.push(ko);
                }
            }
            if copied.is_empty() {
                return Err(format!(
                    "{name}: neither dm-mod.ko nor dax.ko found for kernel {kv}"
                ));
            }
            Ok(format!(
                "{name}: copied {} -> {}/{kv}/{machine}/\n",
                copied.join(", "),
                tree.display()
            ))
        })();
        let _ = fs::remove_dir_all(&tmp);
        report.push_str(&result?);
        if delete_ipk {
            fs::remove_file(ipk)
                .map_err(|e| format!("cannot delete {}: {e}", ipk.display()))?;
        }
    }
    report.push_str(&pack(tree, out, true)?);
    Ok(report)
}

// ---------- squashfs image partition-2 padding ----------
#[derive(Debug, PartialEq)]
struct ImgInfo {
    gpt: bool,
    part2_start: u64, // sectors (512 bytes); GPT: unknown from entry tail
    part2_end: u64,   // exclusive, in sectors
    file_size: u64,
}

fn analyse(head: &[u8], file_size: u64) -> Result<ImgInfo, String> {
    if head.len() < 512 {
        return Err(format!(
            "image is only {file_size} bytes; too small to hold a partition table"
        ));
    }
    if head.len() >= 520 && &head[512..520] == b"EFI PART" {
        // GPT: entries start at LBA 2 (offset 1024), 128 bytes each;
        // partition 2's last LBA is at 1024 + 128 + 40 = 1192.
        if head.len() < 1200 {
            return Err("truncated GPT image (need at least 1200 bytes)".into());
        }
        let last = u64::from_le_bytes(head[1192..1200].try_into().unwrap());
        Ok(ImgInfo {
            gpt: true,
            part2_start: 0,
            part2_end: last + 1,
            file_size,
        })
    } else {
        // MBR: partition entry 2 at 446+16=462; start LBA at +8, count +12.
        let start = u32::from_le_bytes(head[470..474].try_into().unwrap()) as u64;
        let count = u32::from_le_bytes(head[474..478].try_into().unwrap()) as u64;
        if start == 0 || count == 0 {
            return Err("MBR partition 2 is empty (start/count is zero)".into());
        }
        Ok(ImgInfo {
            gpt: false,
            part2_start: start,
            part2_end: start + count,
            file_size,
        })
    }
}

fn read_head(path: &Path) -> Result<(Vec<u8>, u64), String> {
    let mut f = File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let size = f
        .metadata()
        .map_err(|e| format!("cannot stat {}: {e}", path.display()))?
        .len();
    let mut head = vec![0u8; 4096];
    let n = f
        .read(&mut head)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    head.truncate(n);
    Ok((head, size))
}

fn describe(info: &ImgInfo) -> String {
    let filesec = info.file_size / 512;
    let mut s = format!(
        "{} partition table\npartition 2: {}endsec={}\nfilesize={} filesec={}",
        if info.gpt { "GPT" } else { "MBR" },
        if info.gpt {
            String::new()
        } else {
            format!("startsec={} ", info.part2_start)
        },
        info.part2_end,
        info.file_size,
        filesec
    );
    if info.file_size % 512 != 0 {
        s.push_str(&format!(
            "\nfile size is not a multiple of 512 (mod={})",
            info.file_size % 512
        ));
    }
    if info.part2_end > filesec {
        s.push_str(&format!(
            "\npartition 2 extends {} sector(s) past the end of the file",
            info.part2_end - filesec
        ));
    } else {
        s.push_str("\npartition 2 fits inside the file");
    }
    s
}

fn squashfs_fix(path: &Path, dry_run: bool) -> Result<String, String> {
    let img: PathBuf = if path.to_string_lossy().ends_with(".gz") {
        let stripped = path.with_extension("");
        println!("decompressing {} ...", path.display());
        if !dry_run {
            // gzip -dkf writes the .img next to the .gz, like upstream zcat.
            run("gzip", &["-dkf", "--", &path.to_string_lossy()])?;
        }
        if dry_run {
            return Ok(format!(
                "dry-run: would decompress {} to {} and pad partition 2",
                path.display(),
                stripped.display()
            ));
        }
        stripped
    } else if path.to_string_lossy().ends_with(".img") {
        path.to_path_buf()
    } else {
        return Err(format!(
            "invalid file format: {} (expected .img or .img.gz)",
            path.display()
        ));
    };
    if img.starts_with("/dev/") {
        return Err(format!(
            "refusing to pad {}: expected a regular image file, not a device",
            img.display()
        ));
    }
    println!("processing {} ...", img.display());
    let (head, size) = read_head(&img)?;
    let info = analyse(&head, size)?;
    let mut report = describe(&info);
    report.push('\n');

    // 1) align file size to 512
    let mut new_size = size;
    if new_size % 512 != 0 {
        new_size += 512 - new_size % 512;
        report.push_str(&format!("align file size {size} -> {new_size}\n"));
    }
    // 2) extend so partition 2 fits.  Cap the extension: a crafted
    // partition table must not make us write terabytes of zeros.
    // A real combined-squashfs image needs at most a small tail pad.
    let need = info
        .part2_end
        .checked_mul(512)
        .ok_or("partition 2 end overflows 64-bit size")?;
    if need > size + 4 * 1024 * 1024 * 1024 {
        return Err(format!(
            "partition 2 claims to end at {need} bytes, more than 4 GiB past the              {size}-byte file; refusing to pad (corrupt or crafted image?)"
        ));
    }
    if need > new_size {
        report.push_str(&format!(
            "appending {} sector(s) at the end of the file ...\n",
            info.part2_end - new_size / 512
        ));
        new_size = need;
    }
    if new_size == size {
        report.push_str("no need to process the file ...\n");
    } else if dry_run {
        report.push_str(&format!(
            "dry-run: would extend {} from {size} to {new_size} bytes\n",
            img.display()
        ));
    } else {
        let mut f = OpenOptions::new()
            .write(true)
            .open(&img)
            .map_err(|e| format!("cannot open {} for writing: {e}", img.display()))?;
        f.seek(SeekFrom::Start(size))
            .map_err(|e| format!("cannot seek in {}: {e}", img.display()))?;
        // Write real zeros (not just set_len) so the padding is
        // allocated on the USB stick, as upstream dd did.
        let zeros = vec![0u8; 1024 * 1024];
        let mut left = new_size - size;
        while left > 0 {
            let n = left.min(zeros.len() as u64) as usize;
            f.write_all(&zeros[..n])
                .map_err(|e| format!("cannot extend {}: {e}", img.display()))?;
            left -= n as u64;
        }
        f.sync_all()
            .map_err(|e| format!("cannot sync {}: {e}", img.display()))?;
        report.push_str(&format!("extended {} to {new_size} bytes\n", img.display()));
    }
    report.push_str("\n======== SUCCESS =========\n");
    Ok(report)
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        print!("{}", usage());
        return;
    }
    let result: Result<String, String> = match args[0].as_str() {
        "--help" | "-h" | "help" => {
            print!("{}", usage());
            return;
        }
        "--version" | "-V" => {
            println!("ventoy-openwrt {VERSION} (Rust edition)");
            return;
        }
        "pack" => {
            let mut tree = PathBuf::from("ventoy_openwrt");
            let mut out = PathBuf::from("ventoy_openwrt.xz");
            let mut force = false;
            let mut i = 1;
            let mut bad = None;
            while i < args.len() {
                match args[i].as_str() {
                    "-o" | "--output" => {
                        i += 1;
                        if i < args.len() {
                            out = PathBuf::from(&args[i]);
                        } else {
                            bad = Some("missing value for -o".to_string());
                        }
                    }
                    "--force" | "-f" => force = true,
                    other if !other.starts_with('-') => tree = PathBuf::from(other),
                    other => bad = Some(format!("unexpected argument: {other}")),
                }
                i += 1;
            }
            match bad {
                Some(e) => Err(e),
                None => pack(&tree, &out, force),
            }
        }
        "newver" => {
            let mut tree = PathBuf::from("ventoy_openwrt");
            let mut out = PathBuf::from("ventoy_openwrt.xz");
            let mut delete_ipk = false;
            let mut ipks = Vec::new();
            let mut i = 1;
            let mut bad = None;
            while i < args.len() {
                match args[i].as_str() {
                    "--tree" => {
                        i += 1;
                        if i < args.len() {
                            tree = PathBuf::from(&args[i]);
                        } else {
                            bad = Some("missing value for --tree".to_string());
                        }
                    }
                    "-o" | "--output" => {
                        i += 1;
                        if i < args.len() {
                            out = PathBuf::from(&args[i]);
                        } else {
                            bad = Some("missing value for -o".to_string());
                        }
                    }
                    "--delete-ipk" => delete_ipk = true,
                    other if !other.starts_with('-') => ipks.push(PathBuf::from(other)),
                    other => bad = Some(format!("unexpected argument: {other}")),
                }
                i += 1;
            }
            match bad {
                Some(e) => Err(e),
                None => newver(&tree, &out, delete_ipk, &ipks),
            }
        }
        "squashfs-fix" => {
            let dry = args.iter().any(|a| a == "--dry-run");
            let pos: Vec<&String> = args[1..].iter().filter(|a| !a.starts_with("--")).collect();
            if pos.len() != 1 {
                Err("usage: ventoy-openwrt squashfs-fix [--dry-run] FILE.img[.gz]".into())
            } else {
                squashfs_fix(Path::new(pos[0]), dry)
            }
        }
        "inspect" => {
            if args.len() != 2 {
                Err("usage: ventoy-openwrt inspect FILE.img".into())
            } else {
                read_head(Path::new(&args[1]))
                    .and_then(|(head, size)| analyse(&head, size))
                    .map(|info| describe(&info) + "\n")
            }
        }
        other => Err(format!("unknown command: {other}\n\n{}", usage())),
    };
    match result {
        Ok(s) => {
            print!("{s}");
            if !s.ends_with('\n') {
                println!();
            }
        }
        Err(e) => err_exit(&e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mbr_image(start: u32, count: u32) -> Vec<u8> {
        let mut h = vec![0u8; 4096];
        h[470..474].copy_from_slice(&start.to_le_bytes());
        h[474..478].copy_from_slice(&count.to_le_bytes());
        h
    }

    #[test]
    fn mbr_partition2() {
        let info = analyse(&mbr_image(2048, 10000), 2048 * 512).unwrap();
        assert!(!info.gpt);
        assert_eq!(info.part2_start, 2048);
        assert_eq!(info.part2_end, 12048);
    }

    #[test]
    fn gpt_partition2() {
        let mut h = vec![0u8; 4096];
        h[512..520].copy_from_slice(b"EFI PART");
        h[1192..1200].copy_from_slice(&50000u64.to_le_bytes());
        let info = analyse(&h, 4096).unwrap();
        assert!(info.gpt);
        assert_eq!(info.part2_end, 50001);
    }

    #[test]
    fn rejects_truncated_and_empty() {
        assert!(analyse(&[0u8; 100], 100).is_err());
        assert!(analyse(&mbr_image(0, 0), 4096).is_err());
        let mut h = vec![0u8; 600];
        h[512..520].copy_from_slice(b"EFI PART");
        assert!(analyse(&h, 600).is_err());
    }

    #[test]
    fn machine_classification() {
        assert_eq!(machine_of("kmod-dm_5.4.111-1_x86_64.ipk"), "64");
        assert_eq!(machine_of("kmod-dax_5.4.111-1_i386_pentium4.ipk"), "generic");
        assert_eq!(machine_of("kmod-dm_5.4.111-1_i386_pentium-mmx.ipk"), "legacy");
    }
}
