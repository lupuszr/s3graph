//! Private cache owned by the benchmark user. The verified filters/pins file
//! fixes the snapshot and scratch inputs. The directory is a trusted local
//! build output. Writers publish new files by rename and never edit a mapping.
use super::*;
use bytes::Bytes;
use std::{fs::OpenOptions, io::BufWriter, path::PathBuf};
use tempfile::NamedTempFile;

const BUDGET: usize = 4usize << 30;

#[cfg(unix)]
mod mapping {
    use super::*;
    use std::os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    };

    struct ReadOnly {
        file: File,
        ptr: std::ptr::NonNull<libc::c_void>,
        length: usize,
    }

    // SAFETY: the mapping has no writable view. Its file remains open and
    // immutable until Drop. The read lock and mapping are not thread-affine.
    unsafe impl Send for ReadOnly {}
    impl AsRef<[u8]> for ReadOnly {
        fn as_ref(&self) -> &[u8] {
            // SAFETY: mmap succeeded for this exact length; self owns the
            // mapping and the cache never modifies or truncates a live inode.
            unsafe { std::slice::from_raw_parts(self.ptr.as_ptr().cast(), self.length) }
        }
    }
    impl Drop for ReadOnly {
        fn drop(&mut self) {
            // SAFETY: only the last Bytes reference drops this owner.
            unsafe {
                libc::munmap(self.ptr.as_ptr(), self.length);
            }
            let _ = self.file.unlock();
        }
    }
    pub(super) fn load(path: &Path, bound: usize) -> Result<Bytes> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let meta = file.metadata()?;
        // SAFETY: geteuid has no arguments or preconditions.
        ensure!(
            meta.is_file() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o222 == 0,
            "expected an owned, read-only IBF cache"
        );
        file.lock_shared()?;
        let length = usize::try_from(file.metadata()?.len())?;
        ensure!(
            length > 0 && length <= bound && length <= isize::MAX as usize,
            "invalid IBF length"
        );
        // SAFETY: mappings are confined to the benchmark's private, immutable
        // files. Never map an upload, an S3 buffer or an in-place writer.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error().into());
        }
        let ptr = std::ptr::NonNull::new(p).context("null IBF mapping")?;
        Ok(Bytes::from_owner(ReadOnly { file, ptr, length }))
    }
}
#[cfg(not(unix))]
mod mapping {
    use super::*;
    pub(super) fn load(path: &Path, bound: usize) -> Result<Bytes> {
        use std::io::Read;
        let mut data = vec![];
        File::open(path)?
            .take(bound as u64 + 1)
            .read_to_end(&mut data)?;
        ensure!(data.len() <= bound, "invalid IBF length");
        Ok(data.into())
    }
}

fn publish(mut tmp: NamedTempFile, path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o400))?;
    }
    tmp.flush()?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    #[cfg(unix)]
    File::open(path.parent().context("missing cache directory")?)?.sync_all()?;
    Ok(())
}
fn read_bank(rd: &Reader, data: &Path, pin: &Path) -> Result<Interleaved> {
    ensure!(fs::metadata(pin)?.len() == 32, "invalid IBF pin length");
    let pin = fs::read(pin)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid IBF pin"))?;
    let count: usize = (0..rd.catalog.segment_count())
        .map(|i| rd.catalog.sections(i).len())
        .sum();
    let bound = BUDGET
        .saturating_add(64)
        .saturating_add(count.saturating_mul(27));
    Interleaved::from_prepared(rd, mapping::load(data, bound)?, pin, BUDGET)
}

/// An explicit prepared-routes directory is local, trusted benchmark scratch.
/// With no prepared directory, readers retain their original read-only behavior.
pub(super) fn cached(
    rd: &Reader,
    anchor: &Anchor,
    out: &Path,
) -> Result<(Arc<Interleaved>, serde_json::Value)> {
    let start = Instant::now();
    let root = out.join("ibf");
    let pins = Path::new("filters/pins");
    let key = digest(pins)?;
    let mut lines = BufReader::new(File::open(pins)?).lines();
    ensure!(
        lines.next().context("missing pin")?? == anchor.sha256,
        "IBF catalog mismatch"
    );
    let data: PathBuf = root.join(format!("v1-{key}.bin"));
    let pin = root.join(format!("v1-{key}.sha256"));
    let mut built = None;
    if !pin.try_exists()? {
        fs::create_dir_all(&root)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join("build.lock"))?;
        lock.lock()?;
        if !pin.try_exists()? {
            let begin = Instant::now();
            let bank = zipper::bank(rd, anchor)?;
            ensure!(
                digest(pins)? == key,
                "filter pins changed during preparation"
            );
            let build_us = begin.elapsed().as_micros();
            let write = Instant::now();
            let mut tmp = NamedTempFile::new_in(&root)?;
            let mut writer = BufWriter::with_capacity(128 << 10, tmp.as_file_mut());
            let digest = bank.write_prepared(&mut writer)?;
            writer.flush()?;
            drop(writer);
            publish(tmp, &data)?;
            let mut meta = NamedTempFile::new_in(&root)?;
            meta.write_all(&digest)?;
            publish(meta, &pin)?;
            built = Some((build_us, write.elapsed().as_micros(), bank));
        }
    }
    let (bank, build_us, save_us, kind) = if let Some((build, save, bank)) = built {
        (bank, build, save, "built")
    } else {
        (
            Arc::new(read_bank(rd, &data, &pin)?),
            0,
            0,
            if cfg!(unix) { "mmap" } else { "bytes" },
        )
    };
    let report = json!({"storage":kind,"catalog":anchor.sha256,"pins":key,"sha256":hex::encode(fs::read(&pin)?),
        "bit_bytes":bank.bytes(),"file_bytes":fs::metadata(&data)?.len(),"build_us":build_us,"save_us":save_us,
        "elapsed_us":start.elapsed().as_micros()});
    Ok((bank, report))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replacement_keeps_existing_readers_on_their_own_inode() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("planes");
        let store = |v: &[u8]| -> Result<()> {
            let mut file = NamedTempFile::new_in(dir.path())?;
            file.write_all(v)?;
            publish(file, &path)
        };
        store(b"first")?;
        let held = mapping::load(&path, 5)?.slice(1..);
        assert!(mapping::load(&path, 4).is_err());
        store(b"second")?;
        assert_eq!(&held[..], b"irst");
        assert_eq!(&mapping::load(&path, 6)?[..], b"second");
        Ok(())
    }
}
