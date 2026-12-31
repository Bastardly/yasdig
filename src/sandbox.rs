//! sd-cli runs with no network.
//!
//! A model file is data: weights only change the pixels, sd.cpp has no template
//! engine, and its pickle reader keeps REDUCE inert. What a downloaded file *can*
//! do is hit a memory-safety bug in sd.cpp's C++ loaders (GGUF, safetensors,
//! torch zip/pickle) and run code as the user. This is the defence in depth
//! against that: the child can't open an internet socket, and neither can
//! anything it `exec`s (`curl` included) — a seccomp filter is inherited and
//! can't be removed.
//!
//! **Seccomp, not a network namespace.** Ubuntu 23.10+ restricts unprivileged
//! user namespaces through AppArmor, so `unshare(CLONE_NEWUSER|CLONE_NEWNET)`
//! fails on a common distro; a seccomp filter only needs `no_new_privs`, which
//! any process may set on itself.
//!
//! **Allowlist by address family**: `AF_UNIX` and `AF_NETLINK` stay (local only;
//! libudev and a Vulkan loader may use them), every other `socket`/`socketpair`
//! is `EACCES`. `io_uring_setup` is refused too, since `IORING_OP_SOCKET`
//! creates sockets without a `socket` syscall. sd-cli uses none of these.
//!
//! **And no `connect` at all.** A local socket is still a way out: the session
//! D-Bus is one, and systemd's user manager behind it starts any program asked
//! for — outside the sandbox. A datagram socket needs no `connect`, so a local
//! one is refused where it is made. The sockets left above are for what creates and
//! binds (libudev's netlink monitor), not for talking to a service; sd-cli and
//! the agent's driver connect to nothing. A GPU driver that did would lose the
//! card, which stops the run with the reason (`sd::NO_GPU`) rather than
//! falling back to the CPU.
//!
//! **And it writes only inside yasdig's folders** (Landlock, `imp::landlock`,
//! Linux 5.13+): the same loader bug could otherwise write a shell profile and
//! run unconfined at the next login. Reads are left open.
//!
//! **Windows: an AppContainer with no capabilities** — Windows' own app
//! sandbox, and the only one that needs no admin rights (a WFP filter or a
//! firewall rule do; a job object can't touch the network). With no
//! `internetClient`/`privateNetworkClientServer` it has no internet, no LAN and
//! no loopback, every process it starts is in it too, and it opens only files
//! whose ACL names its SID — so [`confine`] first grants it yasdig's own
//! folders ([`Root`]), and the person's documents stay out of its reach.
//!
//! std's `Command` can't pass a process attribute on stable, and the runner
//! needs a `std::process::Child` with piped output, so on Windows `confine`
//! rewrites the command into `yasdig.exe sandbox-run <sd-cli> <args…>`:
//! [`helper_main`] starts sd-cli in the container with the three std handles it
//! was given, inside a kill-on-close job (Stop's `TerminateProcess` on the
//! launcher takes sd-cli with it), and exits with its exit code. A step that
//! fails prints why and exits [`SANDBOX_FAILED`] — sd-cli never starts outside.
//!
//! The network block is enforced by the Windows firewall's filtering engine,
//! which a third-party firewall can replace, so the first confined spawn of a
//! run checks it holds ([`probe`]): `curl.exe`, inside, against a loopback port
//! of ours. A connection that arrives refuses every sd-cli run.
//!
//! Linux on x86_64 and aarch64, and Windows; elsewhere `confine` does nothing
//! and `doctor` says so. `[sandbox] enabled = false` in `startup.toml` (or
//! `YASDIG_NO_SANDBOX=1`) turns it off, for a kernel without seccomp or a
//! Windows where the GPU isn't visible from inside.
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

/// The environment variable that turns the sandbox off.
pub const OPT_OUT: &str = "YASDIG_NO_SANDBOX";

/// The hidden first argument that makes yasdig the Windows launcher.
/// Dispatched before anything else in `main`.
pub const HELPER: &str = "sandbox-run";

/// The launcher's exit code when it couldn't start sd-cli confined.
pub const SANDBOX_FAILED: i32 = 125;

/// How to turn it off, for every message that offers it.
pub const TURN_OFF: &str = "`enabled = false` under [sandbox] in startup.toml";

/// What to do about a GPU that isn't found from inside, for the errors that
/// stop such a run: on Linux with the local-connections rule on, lifting
/// that one rule comes first — it is the part a driver could need — and the
/// whole sandbox's switch after it.
pub fn no_gpu_fix(block_local: bool) -> String {
    if cfg!(target_os = "linux") && block_local {
        format!(
            "First untick Settings → General → Advanced → Block local connections and try again: a few              graphics drivers need one to find the card. If that changes nothing, {TURN_OFF} runs it              without the sandbox."
        )
    } else {
        format!("{TURN_OFF} runs it without the sandbox.")
    }
}

/// Set from `startup.toml` by `Config::load`, before any sd-cli runs.
static OFF_BY_FILE: AtomicBool = AtomicBool::new(false);

pub fn set_off_by_file(off: bool) {
    OFF_BY_FILE.store(off, Ordering::Relaxed);
}

/// True when `startup.toml` says `enabled = false` under `[sandbox]`.
pub fn off_by_file() -> bool {
    OFF_BY_FILE.load(Ordering::Relaxed)
}

/// True when the user set [`OPT_OUT`] (to anything but empty or `0`).
pub fn off_by_env() -> bool {
    std::env::var_os(OPT_OUT).is_some_and(|v| !v.is_empty() && v != "0")
}

/// Turned off, by the file or the environment.
pub fn opted_out() -> bool {
    off_by_file() || off_by_env()
}

/// True when `confine` sandboxes on this build and this run.
pub fn enabled() -> bool {
    imp::SUPPORTED && !opted_out()
}

/// Whether this system can run the sandbox, without spawning anything:
/// the seccomp actions the kernel advertises (`actions_avail`, Linux 4.14+),
/// or whether the AppContainer profile can be made. `None` elsewhere.
pub fn kernel_ready() -> Option<bool> {
    imp::kernel_ready()
}

/// Whether the child's writes are held to its [`Root`]s as well: always in
/// the Windows container; on Linux where the kernel has Landlock (5.13+).
pub fn files_confined() -> bool {
    imp::files_confined()
}

/// A folder sd-cli must reach from inside: Windows grants it to the container
/// (with everything below it); on Linux the writable ones are the only places
/// it may write (`imp::landlock`), and reads are not confined.
#[derive(Debug, Clone, PartialEq)]
pub struct Root {
    pub path: PathBuf,
    /// Write and delete as well as read: `work/`, and the model folders, which
    /// Convert writes into.
    pub write: bool,
}

/// What [`probe`] found.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, PartialEq)]
pub enum Probe {
    /// A connection from inside was refused.
    Held,
    /// Couldn't tell, and why (no `curl.exe`, or it failed some other way).
    Unchecked(String),
    /// A connection from inside got through: the block isn't enforced here.
    Leaks,
}

/// Whether the network block holds, checked once per run (Windows; `None`
/// elsewhere, where the filter is the kernel's and needs no check).
pub fn probe() -> Option<Result<Probe, String>> {
    imp::probe()
}

/// Make `cmd`'s child unable to reach the network, as the command to spawn in
/// its place. A child that can't be confined fails — to spawn, or at once with
/// the reason on stderr — and never runs unconfined. Called on every sd-cli
/// spawn (`SdRunner::run_tail`), after the arguments are read off `cmd`.
///
/// `block_local` is `Settings::sandbox_block_local`: on Linux, whether the
/// child is also refused every `connect` (local services, the session D-Bus).
/// The one rule a person can lift alone, for a graphics driver that needs to
/// connect to find the card; the Windows container has no such part.
pub fn confine(cmd: Command, roots: &[Root], block_local: bool) -> anyhow::Result<Command> {
    if enabled() {
        imp::confine(cmd, roots, block_local)
    } else {
        Ok(cmd)
    }
}

/// `yasdig sandbox-run <program> <args…>`: start `program` in the container,
/// wait, exit with its code.
pub fn helper_main(args: Vec<std::ffi::OsString>) -> ! {
    imp::helper_main(args)
}

/// Append `arg` to a Windows command line the way the MSVC runtime (and
/// Rust's std) split it back: quoted when it holds a space, tab, newline or
/// quote, or is empty; a backslash run doubled before a quote or the closing
/// quote, left alone anywhere else.
#[cfg_attr(not(windows), allow(dead_code))]
fn quote_into(line: &mut Vec<u16>, arg: &[u16]) {
    let (q, bs) = (b'"' as u16, b'\\' as u16);
    let plain = !arg.is_empty() && !arg.iter().any(|&c| c == b' ' as u16 || c == b'\t' as u16 || c == b'\n' as u16 || c == q);
    if plain {
        line.extend_from_slice(arg);
        return;
    }
    line.push(q);
    let mut run = 0;
    for &c in arg {
        if c == bs {
            run += 1;
            continue;
        }
        let n = if c == q { run * 2 + 1 } else { run };
        line.extend(std::iter::repeat_n(bs, n));
        line.push(c);
        run = 0;
    }
    line.extend(std::iter::repeat_n(bs, run * 2));
    line.push(q);
}

/// The folders granted to the container, minus any inside another.
#[cfg_attr(not(windows), allow(dead_code))]
fn outermost(roots: &[Root]) -> Vec<&Root> {
    roots
        .iter()
        .filter(|r| !roots.iter().any(|o| o.path != r.path && r.path.starts_with(&o.path) && (o.write || !r.write)))
        .collect()
}

#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
mod imp {
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    pub const SUPPORTED: bool = true;

    // linux/audit.h; not in the libc crate.
    #[cfg(target_arch = "x86_64")]
    const ARCH: u32 = 0xc000_003e;
    #[cfg(target_arch = "aarch64")]
    const ARCH: u32 = 0xc000_00b7;
    /// x32 syscalls set this bit on x86_64; they would reach `socket` under
    /// another number. No aarch64 syscall number is this large, so the same
    /// check is harmless there.
    const X32_BIT: u32 = 0x4000_0000;

    const LD: u16 = (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16;
    const JEQ: u16 = (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16;
    const JGE: u16 = (libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K) as u16;
    const AND: u16 = (libc::BPF_ALU | libc::BPF_AND | libc::BPF_K) as u16;
    const RET: u16 = (libc::BPF_RET | libc::BPF_K) as u16;

    const fn op(code: u16, jt: u8, jf: u8, k: u32) -> libc::sock_filter {
        libc::sock_filter { code, jt, jf, k }
    }

    // `seccomp_data`: nr at 0, arch at 4, args[0]'s low half at 16, args[1]'s
    // at 24 (little-endian; the kernel reads `domain` and an ioctl's request
    // as 32 bits).
    //
    // The two ioctls type into a terminal: the child's stdin is the one yasdig
    // was started from, and a shell reads what is pushed there. Kernels before
    // 6.2, and later ones with `dev.tty.legacy_tiocsti=1`, let any process do it.
    const DENY: u32 = libc::SECCOMP_RET_ERRNO | libc::EACCES as u32;
    /// `block_connect` also refuses `AF_UNIX` datagram sockets, which reach a
    /// service with `sendto` and no `connect` (an `AF_UNIX` `SOCK_RAW` is one
    /// too, so it is the types that must connect that are listed). False leaves
    /// instruction 7 in place with both jumps falling through and sends 11
    /// straight to ALLOW, so the two filters share every other offset.
    const fn filter(block_connect: bool) -> [libc::sock_filter; 23] {
        [
            /* 0 */ op(LD, 0, 0, 4),
            /* 1 */ op(JEQ, 0, 20, ARCH), // foreign arch → 22
            /* 2 */ op(LD, 0, 0, 0),
            /* 3 */ op(JGE, 16, 0, X32_BIT), // → 20
            /* 4 */ op(JEQ, 5, 0, libc::SYS_socket as u32), // → 10
            /* 5 */ op(JEQ, 4, 0, libc::SYS_socketpair as u32), // → 10
            /* 6 */ op(JEQ, 13, 0, libc::SYS_io_uring_setup as u32), // → 20
            /* 7 */ op(JEQ, if block_connect { 12 } else { 0 }, 0, libc::SYS_connect as u32), // → 20
            /* 8 */ op(JEQ, 4, 0, libc::SYS_ioctl as u32), // → 13
            /* 9 */ op(RET, 0, 0, libc::SECCOMP_RET_ALLOW),
            /* 10 */ op(LD, 0, 0, 16),
            /* 11 */ op(JEQ, if block_connect { 4 } else { 9 }, 0, libc::AF_UNIX as u32), // → 16, or 21
            /* 12 */ op(JEQ, 8, 7, libc::AF_NETLINK as u32), // → 21, else 20
            /* 13 */ op(LD, 0, 0, 24),
            /* 14 */ op(JEQ, 5, 0, libc::TIOCSTI as u32), // → 20
            /* 15 */ op(JEQ, 4, 5, libc::TIOCLINUX as u32), // → 20, else 21
            /* 16 */ op(LD, 0, 0, 24),
            /* 17 */ op(AND, 0, 0, 0xf), // SOCK_TYPE_MASK: without CLOEXEC, NONBLOCK
            /* 18 */ op(JEQ, 2, 0, libc::SOCK_STREAM as u32), // → 21
            /* 19 */ op(JEQ, 1, 0, libc::SOCK_SEQPACKET as u32), // → 21
            /* 20 */ op(RET, 0, 0, DENY),
            /* 21 */ op(RET, 0, 0, libc::SECCOMP_RET_ALLOW),
            /* 22 */ op(RET, 0, 0, libc::SECCOMP_RET_KILL_PROCESS),
        ]
    }
    pub(super) static FILTER: [libc::sock_filter; 23] = filter(true);
    /// With `Settings::sandbox_block_local` off: internet sockets refused,
    /// `connect` and datagrams on the local ones allowed.
    pub(super) static FILTER_LOCAL: [libc::sock_filter; 23] = filter(false);

    /// Permissions, owners and extended attributes, which Landlock doesn't
    /// cover: without this the child could open `~/.ssh` to other users, or
    /// lock the person out of a file. Neither program changes any. The
    /// timestamps stay: Mesa touches its shader cache's.
    const METADATA: &[libc::c_long] = &[
        #[cfg(target_arch = "x86_64")]
        libc::SYS_chmod,
        #[cfg(target_arch = "x86_64")]
        libc::SYS_chown,
        #[cfg(target_arch = "x86_64")]
        libc::SYS_lchown,
        libc::SYS_fchmod,
        libc::SYS_fchmodat,
        452, // fchmodat2 (6.6); one number on every architecture, as below
        libc::SYS_fchown,
        libc::SYS_fchownat,
        libc::SYS_setxattr,
        libc::SYS_lsetxattr,
        libc::SYS_fsetxattr,
        libc::SYS_removexattr,
        libc::SYS_lremovexattr,
        libc::SYS_fremovexattr,
        463, // setxattrat (6.13)
        466, // removexattrat (6.13)
        469, // file_setattr (6.17)
    ];

    /// A second filter that refuses [`METADATA`], on its own so the first
    /// one's offsets stay put. The kernel runs both and the stricter answer
    /// wins, so the architecture and x32 checks up there cover this one.
    pub(super) fn metadata_filter() -> Vec<libc::sock_filter> {
        let n = METADATA.len();
        let mut f = vec![op(LD, 0, 0, 0)];
        // Each jumps over the rest and the ALLOW after them.
        f.extend(METADATA.iter().enumerate().map(|(i, &nr)| op(JEQ, (n - i) as u8, 0, nr as u32)));
        f.push(op(RET, 0, 0, libc::SECCOMP_RET_ALLOW));
        f.push(op(RET, 0, 0, DENY));
        f
    }

    pub fn confine(mut cmd: Command, roots: &[super::Root], block_local: bool) -> anyhow::Result<Command> {
        // The drivers' shader caches, moved inside: `~/.cache` is outside what
        // the child may write, and without a cache Mesa compiles every
        // pipeline again on every run. Under `work/`, the first root.
        if let Some(work) = roots.iter().find(|r| r.write) {
            let cache = work.path.join("gpu-cache");
            if std::fs::create_dir_all(&cache).is_ok() {
                cmd.env("XDG_CACHE_HOME", &cache).env("MESA_SHADER_CACHE_DIR", &cache);
            }
        }
        let mut writable: Vec<std::path::PathBuf> = roots.iter().filter(|r| r.write).map(|r| r.path.clone()).collect();
        for at in 0..writable.len() {
            let root = writable[at].clone();
            linked_dirs(&root, 0, &mut writable);
        }
        let writable: Vec<&std::path::Path> = writable.iter().map(|p| p.as_path()).collect();
        let files = landlock::ruleset(&writable).map_err(|e| {
            anyhow::anyhow!(
                "this kernel has Landlock, but the sandbox's file rules couldn't be set up: {e}. {} runs without the sandbox.",
                super::TURN_OFF
            )
        })?;
        apply(&mut cmd, files, block_local);
        Ok(cmd)
    }

    /// Folders reached through a symlink under `dir` — `models/sdxl` pointing
    /// at another program's model folder is common — which Landlock, going by
    /// where a file really is, would otherwise leave read-only: Convert
    /// writes beside its source. Three levels down, by `d_type` (no stat per
    /// file), so `work/`'s thousands of frames cost nothing.
    fn linked_dirs(dir: &std::path::Path, depth: usize, out: &mut Vec<std::path::PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else {
                continue;
            };
            if t.is_symlink() {
                if let Ok(target) = std::fs::canonicalize(e.path()) {
                    if target.is_dir() && !out.contains(&target) && out.len() < 64 {
                        out.push(target.clone());
                        if depth < 2 {
                            linked_dirs(&target, depth + 1, out);
                        }
                    }
                }
            } else if t.is_dir() && depth < 2 {
                linked_dirs(&e.path(), depth + 1, out);
            }
        }
    }

    /// The file side: Landlock (Linux 5.13+), which like seccomp needs only
    /// `no_new_privs`.
    ///
    /// **Writes only.** The child may create, change, rename and delete only
    /// under the folders it is handed (`Config::sandbox_roots`: `work/` and
    /// the model folders), plus the device nodes a GPU driver opens
    /// read-write (`landlock::devices`). It may not make a symlink even there.
    /// Without it a loader bug's code could not phone home but could still write `~/.bashrc` and run unconfined at the next login.
    /// Reads stay open: a driver reads ICDs, configs and libraries from
    /// places that differ per distro, and a whitelist that misses one is a
    /// GPU that silently isn't found.
    ///
    /// Being in a Landlock domain also stops the child `ptrace`-ing (or
    /// writing `/proc/<pid>/mem` of) anything outside it, and from ABI 6
    /// (Linux 6.12) it may not signal processes outside or connect to their
    /// abstract unix sockets.
    ///
    /// **Best effort where seccomp is not**: a kernel without Landlock (or
    /// with it left out of `lsm=`) runs the child with the network block
    /// alone, and `doctor` says which it is.
    pub(super) mod landlock {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        use std::os::unix::ffi::OsStrExt;
        use std::path::Path;

        // linux/landlock.h; not in the libc crate.
        const CREATE_RULESET_VERSION: u32 = 1;
        const RULE_PATH_BENEATH: u32 = 1;
        const WRITE_FILE: u64 = 1 << 1;
        const REMOVE_DIR: u64 = 1 << 4;
        const REMOVE_FILE: u64 = 1 << 5;
        const MAKE_CHAR: u64 = 1 << 6;
        const MAKE_DIR: u64 = 1 << 7;
        const MAKE_REG: u64 = 1 << 8;
        const MAKE_SOCK: u64 = 1 << 9;
        const MAKE_FIFO: u64 = 1 << 10;
        const MAKE_BLOCK: u64 = 1 << 11;
        const MAKE_SYM: u64 = 1 << 12;
        /// ABI 2: rename and link across folders (refused outright before it).
        const REFER: u64 = 1 << 13;
        /// ABI 3.
        const TRUNCATE: u64 = 1 << 14;
        const SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;
        const SCOPE_SIGNAL: u64 = 1 << 1;

        #[repr(C)]
        struct RulesetAttr {
            handled_access_fs: u64,
            /// ABI 4.
            handled_access_net: u64,
            /// ABI 6.
            scoped: u64,
        }

        #[repr(C, packed)]
        struct PathBeneath {
            allowed_access: u64,
            parent_fd: i32,
        }

        /// The kernel's Landlock ABI, 0 when it has none.
        pub fn abi() -> u32 {
            // SAFETY: a version query; no pointer is read.
            let v = unsafe {
                libc::syscall(libc::SYS_landlock_create_ruleset, std::ptr::null::<u8>(), 0usize, CREATE_RULESET_VERSION)
            };
            v.max(0) as u32
        }

        /// Every write right this ABI knows.
        fn writes(abi: u32) -> u64 {
            let mut w = WRITE_FILE
                | REMOVE_DIR
                | REMOVE_FILE
                | MAKE_CHAR
                | MAKE_DIR
                | MAKE_REG
                | MAKE_SOCK
                | MAKE_FIFO
                | MAKE_BLOCK
                | MAKE_SYM;
            if abi >= 2 {
                w |= REFER;
            }
            if abi >= 3 {
                w |= TRUNCATE;
            }
            w
        }

        fn allow(ruleset: &OwnedFd, path: &Path, access: u64) {
            let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
                return;
            };
            // SAFETY: `c` is a NUL-terminated path; the fd is owned below.
            let fd = unsafe { libc::open(c.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
            if fd < 0 {
                // Not there (a model folder never made): nothing to allow.
                return;
            }
            // SAFETY: just opened, ours alone.
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            let rule = PathBeneath { allowed_access: access, parent_fd: fd.as_raw_fd() };
            // SAFETY: `rule` is the struct the rule type names and outlives the call.
            unsafe {
                libc::syscall(libc::SYS_landlock_add_rule, ruleset.as_raw_fd(), RULE_PATH_BENEATH, &rule as *const PathBeneath, 0u32);
            }
        }

        /// The device nodes a GPU driver or libc opens read-write, by name and
        /// never all of `/dev`: a desktop user can often open `/dev/uinput`,
        /// which is a keyboard to type into any window with, and always their
        /// own terminals. NVIDIA's nodes are numbered, so they are listed.
        fn devices() -> Vec<std::path::PathBuf> {
            let mut out: Vec<std::path::PathBuf> =
                ["dri", "kfd", "dxg", "null", "zero", "full", "random", "urandom"]
                    .iter()
                    .map(|d| Path::new("/dev").join(d))
                    .collect();
            if let Ok(rd) = std::fs::read_dir("/dev") {
                out.extend(rd.flatten().filter(|e| e.file_name().as_bytes().starts_with(b"nvidia")).map(|e| e.path()));
            }
            out
        }

        /// A ruleset that lets writes land only under `writable` and the
        /// device nodes, made in the parent (it allocates) for the child to
        /// enter between fork and exec. `None` without Landlock; an error where
        /// there is one, never a run with less than `doctor` says.
        pub fn ruleset(writable: &[&Path]) -> std::io::Result<Option<OwnedFd>> {
            let abi = abi();
            if abi == 0 {
                return Ok(None);
            }
            let all = writes(abi);
            let attr = RulesetAttr {
                handled_access_fs: all,
                handled_access_net: 0,
                scoped: if abi >= 6 { SCOPE_ABSTRACT_UNIX_SOCKET | SCOPE_SIGNAL } else { 0 },
            };
            // An older kernel takes only the fields it knows, by size.
            let size: usize = if abi >= 6 { 24 } else if abi >= 4 { 16 } else { 8 };
            // SAFETY: `attr` is at least `size` bytes and outlives the call.
            let fd = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, &attr as *const RulesetAttr, size, 0u32) };
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: a new fd, ours alone (close-on-exec by the kernel).
            let ruleset = unsafe { OwnedFd::from_raw_fd(fd as i32) };
            // No symlinks: the unconfined side follows them. `linked_dirs` and
            // `allow` would open a planted link's target to the next run, and
            // yasdig's own writes under `work/` would land on it.
            for dir in writable {
                allow(&ruleset, dir, all & !MAKE_SYM);
            }
            let open_only = WRITE_FILE | if abi >= 3 { TRUNCATE } else { 0 };
            for dev in devices() {
                allow(&ruleset, &dev, open_only);
            }
            allow(&ruleset, Path::new("/dev/shm"), all & !REFER & !MAKE_SYM);
            Ok(Some(ruleset))
        }

        /// Enter the ruleset. Async-signal-safe: one syscall.
        pub fn enter(ruleset: &OwnedFd) -> std::io::Result<()> {
            // SAFETY: a syscall on an fd we hold.
            if unsafe { libc::syscall(libc::SYS_landlock_restrict_self, ruleset.as_raw_fd(), 0u32) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }
    }

    pub fn probe() -> Option<Result<super::Probe, String>> {
        None
    }

    pub fn helper_main(_: Vec<std::ffi::OsString>) -> ! {
        eprintln!("[yasdig sandbox] {} is the Windows launcher; this build confines with seccomp", super::HELPER);
        std::process::exit(super::SANDBOX_FAILED)
    }

    /// `files` is [`landlock::ruleset`]'s, entered before the seccomp filter
    /// goes on. It was made for this child, so entering it must work: a
    /// failure fails the spawn rather than running with less.
    pub fn apply(cmd: &mut Command, files: Option<std::os::fd::OwnedFd>, block_local: bool) {
        let filter: &'static [libc::sock_filter; 23] = if block_local { &FILTER } else { &FILTER_LOCAL };
        let metadata = metadata_filter();
        // SAFETY: runs between fork and exec, so it may only make
        // async-signal-safe calls: three `prctl`s on filters and one syscall
        // on an fd made beforehand, no allocation (`last_os_error` is the
        // `Os` variant, a plain integer).
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if let Some(ruleset) = &files {
                    landlock::enter(ruleset)?;
                }
                for f in [&filter[..], &metadata[..]] {
                    let prog = libc::sock_fprog { len: f.len() as u16, filter: f.as_ptr() as *mut libc::sock_filter };
                    if libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &prog) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }

    pub fn kernel_ready() -> Option<bool> {
        let avail = std::fs::read_to_string("/proc/sys/kernel/seccomp/actions_avail").unwrap_or_default();
        let has = |a: &str| avail.split_whitespace().any(|w| w == a);
        Some(has("errno") && has("kill_process") && has("allow"))
    }

    pub fn files_confined() -> bool {
        landlock::abi() > 0
    }
}

#[cfg(not(any(windows, all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))))]
mod imp {
    use std::process::Command;
    pub const SUPPORTED: bool = false;
    pub fn confine(cmd: Command, _: &[super::Root], _: bool) -> anyhow::Result<Command> {
        Ok(cmd)
    }
    pub fn kernel_ready() -> Option<bool> {
        None
    }
    pub fn files_confined() -> bool {
        false
    }
    pub fn probe() -> Option<Result<super::Probe, String>> {
        None
    }
    pub fn helper_main(_: Vec<std::ffi::OsString>) -> ! {
        eprintln!("[yasdig sandbox] no sandbox on this OS");
        std::process::exit(super::SANDBOX_FAILED)
    }
}

#[cfg(windows)]
mod imp {
    use super::{quote_into, Probe, Root, HELPER, SANDBOX_FAILED};
    use std::ffi::{OsStr, OsString};
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::ptr::{null, null_mut};
    use std::sync::{Mutex, OnceLock};
    use windows_sys::Win32::Foundation::{
        CloseHandle, LocalFree, SetHandleInformation, ERROR_SUCCESS, HANDLE, HANDLE_FLAG_INHERIT,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, GetExplicitEntriesFromAclW, GetNamedSecurityInfoW, SetEntriesInAclW,
        SetNamedSecurityInfoW, EXPLICIT_ACCESS_W, GRANT_ACCESS, NO_MULTIPLE_TRUSTEE, SET_ACCESS, SE_FILE_OBJECT,
        TRUSTEE_IS_SID, TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::Isolation::{
        CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName, GetAppContainerFolderPath,
    };
    use windows_sys::Win32::Security::{
        EqualSid, FreeSid, ACL, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_CAPABILITIES,
        SUB_CONTAINERS_AND_OBJECTS_INHERIT,
    };
    use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE};
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess, InitializeProcThreadAttributeList,
        ResumeThread, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject, CREATE_SUSPENDED,
        EXTENDED_STARTUPINFO_PRESENT, INFINITE, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
        PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
    };

    pub const SUPPORTED: bool = true;

    /// The container's name: one profile for every sd-cli run, so the folder
    /// grants are made once. Windows keeps it under
    /// `%LOCALAPPDATA%\Packages\yasdig.sd-cli`.
    const NAME: &str = "yasdig.sd-cli";

    const WRITE: u32 = FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE;
    const READ: u32 = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;

    fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
    }

    fn os_error(what: &str, code: u32) -> String {
        format!("{what}: {}", std::io::Error::from_raw_os_error(code as i32))
    }

    fn last_error(what: &str) -> String {
        format!("{what}: {}", std::io::Error::last_os_error())
    }

    /// The container's SID, freed on drop.
    struct Sid(PSID);

    impl Drop for Sid {
        fn drop(&mut self) {
            // SAFETY: both profile calls hand back a SID for `FreeSid`.
            unsafe { FreeSid(self.0) };
        }
    }

    /// The profile, made the first time and derived after: creating one that
    /// exists fails with "already exists", and deriving is the documented way
    /// back to its SID. Neither needs admin rights.
    fn container() -> Result<Sid, String> {
        let name = wide(NAME);
        let display = wide("yasdig sd-cli sandbox");
        let mut sid: PSID = null_mut();
        // SAFETY: valid NUL-terminated strings, no capabilities, an out pointer.
        let made = unsafe {
            CreateAppContainerProfile(name.as_ptr(), display.as_ptr(), display.as_ptr(), null(), 0, &mut sid)
        };
        if made >= 0 {
            return Ok(Sid(sid));
        }
        // SAFETY: as above.
        let derived = unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) };
        if derived >= 0 {
            Ok(Sid(sid))
        } else {
            Err(format!("creating the AppContainer profile failed (HRESULT {made:#010x}, then {derived:#010x})"))
        }
    }

    pub fn kernel_ready() -> Option<bool> {
        Some(container().is_ok())
    }

    /// The container opens only what it was granted.
    pub fn files_confined() -> bool {
        true
    }

    /// Paths already granted this run; a grant is checked once per path.
    static GRANTED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// Give the container `mask` on `path` and everything below it, unless an
    /// inheritable grant of at least that is already there — adding one
    /// rewrites every file's ACL below, which is quick for a models folder
    /// and a second or two for a full `work/`, so only the first time.
    fn grant(sid: &Sid, path: &Path, mask: u32) -> Result<(), String> {
        let name = wide(path);
        let mut dacl: *mut ACL = null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: out pointers; `sd` owns `dacl` and is freed below.
        let got = unsafe {
            GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut sd,
            )
        };
        if got != ERROR_SUCCESS {
            return Err(os_error(&format!("reading the permissions of {}", path.display()), got));
        }
        let result = (|| {
            // No DACL (FAT, exFAT) is no access check at all.
            if dacl.is_null() || has_grant(sid, dacl, mask) {
                return Ok(());
            }
            let entry = EXPLICIT_ACCESS_W {
                grfAccessPermissions: mask,
                grfAccessMode: GRANT_ACCESS,
                grfInheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: null_mut(),
                    MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
                    ptstrName: sid.0 as *mut u16,
                },
            };
            let mut new: *mut ACL = null_mut();
            // SAFETY: one entry, the old DACL, an out pointer freed below.
            let set = unsafe { SetEntriesInAclW(1, &entry, dacl, &mut new) };
            if set != ERROR_SUCCESS {
                return Err(os_error("building the sandbox's permission", set));
            }
            // SAFETY: a NUL-terminated path and the ACL just built.
            let put = unsafe {
                SetNamedSecurityInfoW(
                    name.as_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    new,
                    null(),
                )
            };
            // SAFETY: `SetEntriesInAclW` allocates with `LocalAlloc`.
            unsafe { LocalFree(new as _) };
            if put != ERROR_SUCCESS {
                return Err(os_error(
                    &format!(
                        "letting sd-cli's sandbox into {} (move the yasdig folder somewhere you own, \
                         or set {})",
                        path.display(),
                        super::TURN_OFF
                    ),
                    put,
                ));
            }
            Ok(())
        })();
        // SAFETY: allocated by `GetNamedSecurityInfoW` with `LocalAlloc`.
        unsafe { LocalFree(sd as _) };
        result
    }

    /// An explicit, inheritable allow entry for the container with every bit
    /// of `mask`.
    fn has_grant(sid: &Sid, dacl: *mut ACL, mask: u32) -> bool {
        let mut n = 0u32;
        let mut list: *mut EXPLICIT_ACCESS_W = null_mut();
        // SAFETY: a valid DACL and out pointers; `list` is freed below.
        if unsafe { GetExplicitEntriesFromAclW(dacl, &mut n, &mut list) } != ERROR_SUCCESS || list.is_null() {
            return false;
        }
        // SAFETY: `n` entries at `list`.
        let entries = unsafe { std::slice::from_raw_parts(list, n as usize) };
        let found = entries.iter().any(|e| {
            e.Trustee.TrusteeForm == TRUSTEE_IS_SID
                && (e.grfAccessMode == GRANT_ACCESS || e.grfAccessMode == SET_ACCESS)
                && e.grfAccessPermissions & mask == mask
                && e.grfInheritance & SUB_CONTAINERS_AND_OBJECTS_INHERIT == SUB_CONTAINERS_AND_OBJECTS_INHERIT
                // SAFETY: a SID trustee's name is its SID.
                && unsafe { EqualSid(e.Trustee.ptstrName as PSID, sid.0) } != 0
        });
        // SAFETY: allocated with `LocalAlloc`.
        unsafe { LocalFree(list as _) };
        found
    }

    fn grant_all(roots: &[Root]) -> Result<(), String> {
        let sid = container()?;
        let mut done = GRANTED.lock().unwrap_or_else(|e| e.into_inner());
        for r in super::outermost(roots) {
            if done.contains(&r.path) || !r.path.exists() {
                continue;
            }
            grant(&sid, &r.path, if r.write { WRITE } else { READ })?;
            done.push(r.path.clone());
        }
        Ok(())
    }

    pub fn confine(cmd: Command, roots: &[Root], _: bool) -> anyhow::Result<Command> {
        grant_all(roots).map_err(anyhow::Error::msg)?;
        match probe().expect("Windows probes") {
            Ok(Probe::Leaks) => anyhow::bail!(
                "Windows isn't enforcing the sd-cli sandbox's network block on this machine (a test \
                 connection from inside it got through — a third-party firewall can replace the one \
                 that does), so sd-cli won't run. {} runs it without the sandbox.",
                super::TURN_OFF
            ),
            Ok(_) => {}
            Err(e) => anyhow::bail!("the sd-cli sandbox can't start: {e}. {} runs sd-cli without it.", super::TURN_OFF),
        }
        let mut wrapped = Command::new(std::env::current_exe()?);
        wrapped.arg(HELPER).arg(cmd.get_program()).args(cmd.get_args());
        if let Some(dir) = cmd.get_current_dir() {
            wrapped.current_dir(dir);
        }
        for (k, v) in cmd.get_envs() {
            match v {
                Some(v) => wrapped.env(k, v),
                None => wrapped.env_remove(k),
            };
        }
        // A real handle, so it can go on the child's handle list (a console
        // one can't); sd-cli reads nothing.
        wrapped.stdin(Stdio::null());
        Ok(wrapped)
    }

    pub fn helper_main(args: Vec<OsString>) -> ! {
        let Some((program, rest)) = args.split_first() else {
            eprintln!("[yasdig sandbox] usage: yasdig {HELPER} <program> <args…>");
            std::process::exit(SANDBOX_FAILED);
        };
        // The user's temp folder is outside the container; its own isn't.
        if let Ok(temp) = container_temp() {
            std::env::set_var("TEMP", &temp);
            std::env::set_var("TMP", &temp);
        }
        // SAFETY: plain handle queries.
        let own = unsafe {
            [GetStdHandle(STD_INPUT_HANDLE), GetStdHandle(STD_OUTPUT_HANDLE), GetStdHandle(STD_ERROR_HANDLE)]
        };
        match launch(Path::new(program), rest, own) {
            Ok(code) => std::process::exit(code as i32),
            Err(e) => {
                eprintln!("[yasdig sandbox] {e} — sd-cli was not started. {} runs it without the sandbox.", super::TURN_OFF);
                std::process::exit(SANDBOX_FAILED);
            }
        }
    }

    /// `%LOCALAPPDATA%\Packages\yasdig.sd-cli\AC\Temp`.
    fn container_temp() -> Result<PathBuf, String> {
        let sid = container()?;
        let mut text: *mut u16 = null_mut();
        // SAFETY: a valid SID and an out pointer freed with `LocalFree`.
        if unsafe { ConvertSidToStringSidW(sid.0, &mut text) } == 0 {
            return Err(last_error("naming the container"));
        }
        let mut folder: *mut u16 = null_mut();
        // SAFETY: the SID string, an out pointer freed with `CoTaskMemFree`.
        let hr = unsafe { GetAppContainerFolderPath(text, &mut folder) };
        // SAFETY: as above.
        unsafe { LocalFree(text as _) };
        if hr < 0 || folder.is_null() {
            return Err(format!("finding the container's folder (HRESULT {hr:#010x})"));
        }
        // SAFETY: a NUL-terminated string from the call above.
        let path = unsafe {
            let len = (0..).take_while(|&i| *folder.add(i) != 0).count();
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(folder, len));
            CoTaskMemFree(folder as _);
            PathBuf::from(s).join("Temp")
        };
        std::fs::create_dir_all(&path).map_err(|e| format!("creating {}: {e}", path.display()))?;
        Ok(path)
    }

    /// Start `program` in the container with `stdio` as its stdin, stdout and
    /// stderr (the only handles it inherits), wait for it and everything it
    /// starts, and hand back its exit code.
    pub(super) fn launch(program: &Path, args: &[OsString], stdio: [HANDLE; 3]) -> Result<u32, String> {
        let sid = container()?;
        let mut caps = SECURITY_CAPABILITIES {
            AppContainerSid: sid.0,
            Capabilities: null_mut(),
            CapabilityCount: 0,
            Reserved: 0,
        };
        let mut inherit: Vec<HANDLE> = Vec::new();
        for &h in &stdio {
            if !h.is_null() && h != INVALID_HANDLE_VALUE && !inherit.contains(&h) {
                // SAFETY: a handle of ours. The list below is what limits
                // inheritance to these three, so the flag must be on.
                unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
                inherit.push(h);
            }
        }

        let mut size = 0usize;
        // SAFETY: the documented size query; it fails with the size set.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut size) };
        let mut buf = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
        let list = buf.as_mut_ptr() as *mut core::ffi::c_void;
        // SAFETY: `buf` is at least `size` bytes and outlives the list.
        if unsafe { InitializeProcThreadAttributeList(list, 2, 0, &mut size) } == 0 {
            return Err(last_error("preparing the process attributes"));
        }
        struct List(*mut core::ffi::c_void);
        impl Drop for List {
            fn drop(&mut self) {
                // SAFETY: initialised above.
                unsafe { DeleteProcThreadAttributeList(self.0) };
            }
        }
        let _list = List(list);
        // SAFETY: `caps` and `inherit` outlive `CreateProcessW` below.
        unsafe {
            if UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                &mut caps as *mut _ as *const _,
                std::mem::size_of::<SECURITY_CAPABILITIES>(),
                null_mut(),
                null(),
            ) == 0
            {
                return Err(last_error("asking for the AppContainer"));
            }
            if !inherit.is_empty()
                && UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                    inherit.as_ptr() as *const _,
                    inherit.len() * std::mem::size_of::<HANDLE>(),
                    null_mut(),
                    null(),
                ) == 0
            {
                return Err(last_error("limiting the inherited handles"));
            }
        }

        // SAFETY: all-zero is a valid STARTUPINFOEXW.
        let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = stdio[0];
        si.StartupInfo.hStdOutput = stdio[1];
        si.StartupInfo.hStdError = stdio[2];
        si.lpAttributeList = list;

        let app = wide(program);
        let mut line = Vec::new();
        quote_into(&mut line, &program.as_os_str().encode_wide().collect::<Vec<_>>());
        for a in args {
            line.push(b' ' as u16);
            quote_into(&mut line, &a.encode_wide().collect::<Vec<_>>());
        }
        line.push(0);

        // SAFETY: all-zero is a valid PROCESS_INFORMATION out value.
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: NUL-terminated strings, a mutable command line as the API
        // wants, the extended startup info built above.
        let made = unsafe {
            CreateProcessW(
                app.as_ptr(),
                line.as_mut_ptr(),
                null(),
                null(),
                1,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED,
                null(),
                null(),
                &si as *const STARTUPINFOEXW as *const STARTUPINFOW,
                &mut pi,
            )
        };
        if made == 0 {
            return Err(last_error(&format!("starting {} in the AppContainer", program.display())));
        }
        // SAFETY: handles from `CreateProcessW` and a fresh job, all closed
        // below. The job closes last: with kill-on-close, that ends whatever
        // the child left running — and the launcher being killed closes it too.
        unsafe {
            let job = CreateJobObjectW(null(), null());
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let held = !job.is_null()
                && SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &limits as *const _ as *const _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                ) != 0
                && AssignProcessToJobObject(job, pi.hProcess) != 0;
            let result = if !held {
                let e = last_error("putting it in a job object");
                TerminateProcess(pi.hProcess, SANDBOX_FAILED as u32);
                Err(e)
            } else if ResumeThread(pi.hThread) == u32::MAX {
                let e = last_error("resuming it");
                TerminateProcess(pi.hProcess, SANDBOX_FAILED as u32);
                Err(e)
            } else if WaitForSingleObject(pi.hProcess, INFINITE) != WAIT_OBJECT_0 {
                Err(last_error("waiting for it"))
            } else {
                let mut code = 0u32;
                if GetExitCodeProcess(pi.hProcess, &mut code) == 0 {
                    Err(last_error("reading its exit code"))
                } else {
                    Ok(code)
                }
            };
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
            if !job.is_null() {
                CloseHandle(job);
            }
            result
        }
    }

    static PROBE: OnceLock<Result<Probe, String>> = OnceLock::new();

    pub fn probe() -> Option<Result<Probe, String>> {
        Some(PROBE.get_or_init(check).clone())
    }

    /// `curl.exe` from inside against a loopback port of ours. Loopback is
    /// blocked for a container by the same filtering engine as the internet,
    /// and a port here needs no network to test with. What decides is whether
    /// a connection *arrived*, not curl's exit code, so a curl that fails some
    /// other way can't read as a block.
    fn check() -> Result<Probe, String> {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let curl = PathBuf::from(root).join("System32").join("curl.exe");
        if !curl.is_file() {
            return Ok(Probe::Unchecked("no curl.exe to try a connection with".into()));
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("opening a test port: {e}"))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let args: Vec<OsString> =
            ["-s", "-o", "NUL", "--connect-timeout", "3", "--max-time", "4", &format!("http://127.0.0.1:{port}/")]
                .iter()
                .map(OsString::from)
                .collect();
        let code = launch(&curl, &args, null_stdio()?.handles())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        if listener.accept().is_ok() {
            return Ok(Probe::Leaks);
        }
        // Nothing arrived, and curl says it couldn't connect (7) or gave up
        // waiting (28, a dropped SYN): blocked. Anything else, it may never
        // have tried.
        Ok(if code == 7 || code == 28 { Probe::Held } else { Probe::Unchecked(format!("curl exited {code}")) })
    }

    /// NUL as stdin, stdout and stderr, for a child of the server's own (the
    /// probe, the tests): never the server's console handles, which the
    /// handle list would have to mark inheritable for every later spawn.
    pub(super) struct NullStdio(std::fs::File);

    impl NullStdio {
        pub(super) fn handles(&self) -> [HANDLE; 3] {
            use std::os::windows::io::AsRawHandle;
            let h = self.0.as_raw_handle() as HANDLE;
            [h, h, h]
        }
    }

    pub(super) fn null_stdio() -> Result<NullStdio, String> {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("NUL")
            .map(NullStdio)
            .map_err(|e| format!("opening NUL: {e}"))
    }
}

#[cfg(all(test, target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
mod tests {
    use super::imp::{apply, FILTER, FILTER_LOCAL};
    use std::process::Command;

    /// Runs the filter the way the kernel does, over a `seccomp_data` laid out
    /// as nr, arch, ip, args — so a wrong jump offset fails here, not in a
    /// child that dies or, worse, runs unconfined.
    fn verdict(nr: u32, arch: u32, arg0: u32) -> u32 {
        run(&FILTER, nr, arch, arg0)
    }

    fn run(filter: &[libc::sock_filter], nr: u32, arch: u32, arg0: u32) -> u32 {
        run2(filter, nr, arch, arg0, 0)
    }

    fn run2(filter: &[libc::sock_filter], nr: u32, arch: u32, arg0: u32, arg1: u32) -> u32 {
        let mut data = [0u8; 64];
        data[0..4].copy_from_slice(&nr.to_le_bytes());
        data[4..8].copy_from_slice(&arch.to_le_bytes());
        data[16..20].copy_from_slice(&arg0.to_le_bytes());
        data[24..28].copy_from_slice(&arg1.to_le_bytes());
        let (mut pc, mut acc) = (0usize, 0u32);
        loop {
            let f = &filter[pc];
            let class = (f.code & 0x07) as u32;
            match class {
                c if c == libc::BPF_LD => {
                    let k = f.k as usize;
                    acc = u32::from_le_bytes(data[k..k + 4].try_into().unwrap());
                    pc += 1;
                }
                c if c == libc::BPF_ALU => {
                    acc &= f.k;
                    pc += 1;
                }
                c if c == libc::BPF_JMP => {
                    let taken = if (f.code as u32 & 0xf0) == libc::BPF_JEQ { acc == f.k } else { acc >= f.k };
                    pc += 1 + if taken { f.jt } else { f.jf } as usize;
                }
                _ => return f.k,
            }
        }
    }

    #[test]
    fn the_filter_refuses_internet_sockets_and_nothing_else() {
        let arch = verdict(0, 0, 0); // any foreign arch
        assert_eq!(arch, libc::SECCOMP_RET_KILL_PROCESS);
        let a = super::imp::FILTER[1].k;
        let deny = libc::SECCOMP_RET_ERRNO | libc::EACCES as u32;
        let socket = libc::SYS_socket as u32;
        let pair = libc::SYS_socketpair as u32;
        for fam in [libc::AF_INET, libc::AF_INET6, libc::AF_PACKET, libc::AF_BLUETOOTH] {
            assert_eq!(verdict(socket, a, fam as u32), deny, "socket({fam})");
            assert_eq!(verdict(pair, a, fam as u32), deny, "socketpair({fam})");
        }
        assert_eq!(verdict(socket, a, libc::AF_NETLINK as u32), libc::SECCOMP_RET_ALLOW);
        for nr in [socket, pair] {
            let unix = |f: &[libc::sock_filter], kind: i32| {
                run2(f, nr, a, libc::AF_UNIX as u32, (kind | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK) as u32)
            };
            for kind in [libc::SOCK_STREAM, libc::SOCK_SEQPACKET] {
                assert_eq!(unix(&FILTER, kind), libc::SECCOMP_RET_ALLOW);
            }
            // These reach a service with no `connect`.
            for kind in [libc::SOCK_DGRAM, libc::SOCK_RAW] {
                assert_eq!(unix(&FILTER, kind), deny);
                assert_eq!(unix(&FILTER_LOCAL, kind), libc::SECCOMP_RET_ALLOW);
            }
        }
        assert_eq!(verdict(libc::SYS_io_uring_setup as u32, a, 0), deny);
        // Whatever the socket: the first argument is an fd, not a family.
        for fd in [3, libc::AF_UNIX as u32, libc::AF_NETLINK as u32] {
            assert_eq!(verdict(libc::SYS_connect as u32, a, fd), deny, "connect on fd {fd}");
        }
        for nr in [libc::SYS_bind, libc::SYS_sendto, libc::SYS_recvmsg] {
            assert_eq!(verdict(nr as u32, a, 3), libc::SECCOMP_RET_ALLOW);
        }
        assert_eq!(verdict(0x4000_0000 + socket, a, libc::AF_INET as u32), deny);
        for nr in [libc::SYS_openat, libc::SYS_read, libc::SYS_mmap, libc::SYS_ioctl] {
            assert_eq!(verdict(nr as u32, a, libc::AF_INET as u32), libc::SECCOMP_RET_ALLOW);
        }
    }

    /// Against the real kernel: permissions can't be changed, even on a file
    /// the child may write, and its timestamps can (Mesa's cache does).
    #[test]
    fn a_confined_child_cannot_change_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let f = super::imp::metadata_filter();
        for nr in [libc::SYS_fchmod, libc::SYS_fchownat, libc::SYS_setxattr, 469] {
            assert_eq!(run(&f, nr as u32, 0, 0), libc::SECCOMP_RET_ERRNO | libc::EACCES as u32, "syscall {nr}");
        }
        for nr in [libc::SYS_openat, libc::SYS_utimensat, libc::SYS_ioctl, libc::SYS_getxattr] {
            assert_eq!(run(&f, nr as u32, 0, 0), libc::SECCOMP_RET_ALLOW, "syscall {nr}");
        }
        let file = std::env::temp_dir().join(format!("yasdig-mode-{}", std::process::id()));
        std::fs::write(&file, "mine").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let sh = |script: &str| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script, "sh"]).arg(&file).stderr(std::process::Stdio::null());
            apply(&mut cmd, None, true);
            cmd.status().unwrap().success()
        };
        assert!(!sh("chmod 644 \"$1\""));
        assert!(sh("touch \"$1\""));
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_file(&file);
    }

    /// Typing into the terminal yasdig was started from is refused, and no
    /// other ioctl is: the GPU driver lives on them.
    #[test]
    fn the_filter_refuses_typing_into_a_terminal() {
        let a = FILTER[1].k;
        let deny = libc::SECCOMP_RET_ERRNO | libc::EACCES as u32;
        for f in [&FILTER, &FILTER_LOCAL] {
            let ioctl = |request: u32| run2(f, libc::SYS_ioctl as u32, a, 0, request);
            assert_eq!(ioctl(libc::TIOCSTI as u32), deny);
            assert_eq!(ioctl(libc::TIOCLINUX as u32), deny);
            // TCGETS, and a DRM request (`DRM_IOCTL_VERSION`).
            for ok in [libc::TCGETS as u32, 0xc040_6400] {
                assert_eq!(ioctl(ok), libc::SECCOMP_RET_ALLOW, "ioctl {ok:#x}");
            }
        }
    }

    /// Against the real kernel: one run can't leave a symlink that opens its
    /// target to the next, neither inside a root nor in place of one, and a
    /// device node that isn't on the list can't be opened to write.
    #[test]
    fn a_confined_child_cannot_widen_the_next_run() {
        if super::imp::landlock::abi() == 0 {
            eprintln!("skipped: this kernel has no Landlock");
            return;
        }
        let base = std::env::temp_dir().join(format!("yasdig-widen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for d in ["work", "models/video", "home"] {
            std::fs::create_dir_all(base.join(d)).unwrap();
        }
        std::fs::write(base.join("home/bashrc"), "mine").unwrap();
        let roots = ["work", "models", "models/video"].map(|d| super::Root { path: base.join(d), write: true });
        let sh = |script: &str| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]).current_dir(&base).stderr(std::process::Stdio::null());
            super::imp::confine(cmd, &roots, true).unwrap().status().unwrap().success()
        };
        assert!(!sh("ln -s ../home work/x"), "no link inside a root");
        assert!(sh("rmdir models/video"), "a nested root is inside a writable one");
        assert!(!sh("ln -s ../home models/video"), "no link in place of a root");
        assert!(!sh("ln home/bashrc work/h"), "no hard link to a file outside");
        assert!(!sh("echo x >> home/bashrc"), "the next run is no wider");
        assert_eq!(std::fs::read_to_string(base.join("home/bashrc")).unwrap(), "mine");
        // Any user may write /dev/tty by its mode; without a terminal the open
        // fails anyway, so /dev/uinput and /dev/fuse are tried where they open.
        for dev in ["/dev/uinput", "/dev/fuse", "/dev/tty"] {
            if std::fs::OpenOptions::new().read(true).write(true).open(dev).is_ok() {
                assert!(!sh(&format!("exec 3<>{dev}")), "{dev} stays shut");
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// With the local-connections rule lifted (`Settings::sandbox_block_local`
    /// off) the filter differs in `connect` and local datagrams alone.
    #[test]
    fn lifting_the_local_rule_allows_connect_and_nothing_else() {
        let a = FILTER[1].k;
        let deny = libc::SECCOMP_RET_ERRNO | libc::EACCES as u32;
        assert_eq!(run(&FILTER_LOCAL, libc::SYS_connect as u32, a, 3), libc::SECCOMP_RET_ALLOW);
        for (nr, arg) in [
            (libc::SYS_socket, libc::AF_INET),
            (libc::SYS_socket, libc::AF_NETLINK),
            (libc::SYS_socketpair, libc::AF_INET6),
            (libc::SYS_io_uring_setup, 0),
            (libc::SYS_openat, 0),
        ] {
            assert_eq!(run(&FILTER_LOCAL, nr as u32, a, arg as u32), verdict(nr as u32, a, arg as u32), "syscall {nr}");
        }
        assert_eq!(run(&FILTER_LOCAL, libc::SYS_socket as u32, a, libc::AF_INET as u32), deny);
        assert_eq!(run(&FILTER_LOCAL, 0, 0, 0), libc::SECCOMP_RET_KILL_PROCESS);
    }

    /// Against the real kernel: bash's `/dev/tcp` to a listener on loopback
    /// connects unconfined and is refused confined.
    #[test]
    fn a_confined_child_cannot_connect() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let script = format!("exec 3<>/dev/tcp/127.0.0.1/{port}");
        let run = |confined: bool| {
            let mut cmd = Command::new("bash");
            cmd.args(["-c", &script]).stderr(std::process::Stdio::null());
            if confined {
                apply(&mut cmd, None, true);
            }
            cmd.status()
        };
        let Ok(open) = run(false) else {
            eprintln!("skipped: no bash to try a connection with");
            return;
        };
        assert!(open.success(), "the unconfined connect should work");
        assert!(!run(true).unwrap().success(), "the confined connect must fail");

        let mut ok = Command::new("sh");
        ok.args(["-c", "true"]);
        apply(&mut ok, None, true);
        assert!(ok.status().unwrap().success(), "a confined child otherwise runs");
    }

    /// Against the real kernel: a local socket (the session D-Bus is one) is
    /// connected to unconfined and refused confined.
    #[test]
    fn a_confined_child_cannot_connect_to_a_local_socket() {
        let dir = std::env::temp_dir().join(format!("yasdig-unix-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bus");
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        // curl (already what downloads run), not answered: unconfined it
        // connects and times out (28), confined it can't connect (7).
        let run = |confined: Option<bool>| {
            let mut cmd = Command::new("curl");
            cmd.args(["-s", "-o", "/dev/null", "--max-time", "1", "--unix-socket"])
                .arg(&path)
                .arg("http://localhost/")
                .stderr(std::process::Stdio::null());
            if let Some(block_local) = confined {
                apply(&mut cmd, None, block_local);
            }
            cmd.status().map(|s| s.code())
        };
        match run(None) {
            Ok(open) => {
                assert_eq!(open, Some(28), "the unconfined connect should arrive and wait");
                assert_eq!(run(Some(true)).unwrap(), Some(7), "the confined connect must be refused");
                assert_eq!(run(Some(false)).unwrap(), Some(28), "with the rule lifted it connects again");
            }
            Err(_) => eprintln!("skipped: no curl to try a connection with"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Against the real kernel: a confined child writes, renames and deletes
    /// under its root and opens /dev/null, and can't create a file beside the
    /// root or change one that is already there.
    #[test]
    fn a_confined_child_writes_only_under_its_roots() {
        if super::imp::landlock::abi() == 0 {
            eprintln!("skipped: this kernel has no Landlock");
            return;
        }
        let base = std::env::temp_dir().join(format!("yasdig-landlock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (inside, outside) = (base.join("work"), base.join("home"));
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("bashrc"), "mine").unwrap();
        let sh = |script: &str| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]).current_dir(&base).stderr(std::process::Stdio::null());
            let cmd = super::imp::confine(cmd, &[super::Root { path: inside.clone(), write: true }], true).unwrap();
            let mut cmd = cmd;
            cmd.status().unwrap().success()
        };
        assert!(sh("echo x > work/a.part && mv work/a.part work/a && mkdir work/d && mv work/a work/d/a && rm work/d/a"));
        assert!(sh("echo x > /dev/null && cat home/bashrc > work/copy"), "reads and device nodes stay open");
        assert!(!sh("echo x > home/new"), "no new file outside");
        assert!(!sh("echo x >> home/bashrc"), "no change to a file outside");
        assert!(!sh("rm home/bashrc") && !sh("mv work/copy home/copy"), "no delete, no move out");
        assert_eq!(std::fs::read_to_string(outside.join("bashrc")).unwrap(), "mine");
        assert!(inside.join("gpu-cache").is_dir(), "the shader cache moved inside");
        // A folder linked into a root is written through the link.
        let elsewhere = base.join("comfy");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, inside.join("sdxl")).unwrap();
        assert!(sh("echo x > work/sdxl/converted.gguf") && elsewhere.join("converted.gguf").exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod quoting {
    use super::{outermost, quote_into, Root};
    use std::path::PathBuf;

    /// The MSVC runtime's split (2008 and later), the one sd-cli's `main`
    /// gets its `argv` from, written out from Microsoft's rules so the quoting
    /// is checked on every OS rather than only on a Windows runner.
    fn split(line: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut chars = line.chars().peekable();
        loop {
            while chars.peek().is_some_and(|c| *c == ' ' || *c == '\t') {
                chars.next();
            }
            if chars.peek().is_none() {
                return out;
            }
            let (mut arg, mut quoted) = (String::new(), false);
            while let Some(&c) = chars.peek() {
                if !quoted && (c == ' ' || c == '\t') {
                    break;
                }
                chars.next();
                match c {
                    '\\' => {
                        let mut n = 1;
                        while chars.peek() == Some(&'\\') {
                            chars.next();
                            n += 1;
                        }
                        if chars.peek() == Some(&'"') {
                            arg.extend(std::iter::repeat_n('\\', n / 2));
                            if n % 2 == 1 {
                                chars.next();
                                arg.push('"');
                            }
                        } else {
                            arg.extend(std::iter::repeat_n('\\', n));
                        }
                    }
                    '"' if quoted && chars.peek() == Some(&'"') => {
                        chars.next();
                        arg.push('"');
                    }
                    '"' => quoted = !quoted,
                    c => arg.push(c),
                }
            }
            out.push(arg);
        }
    }

    #[test]
    fn every_argument_comes_back_as_it_went_in() {
        let args = [
            "-p",
            "a cat, (sitting:1.2) on \"the\" mat",
            "",
            r"C:\models\sdxl\x.safetensors",
            r"C:\path with space\",
            r"ends in two\\",
            r#"a\"b"#,
            r#"\\"quoted"\\"#,
            "tab\there",
            "line\nbreak",
            "naïve — 日本",
        ];
        let mut line = Vec::new();
        quote_into(&mut line, &"sd-cli.exe".encode_utf16().collect::<Vec<_>>());
        for a in args {
            line.push(b' ' as u16);
            quote_into(&mut line, &a.encode_utf16().collect::<Vec<_>>());
        }
        let back = split(&String::from_utf16(&line).unwrap());
        assert_eq!(back[0], "sd-cli.exe");
        assert_eq!(&back[1..], &args.map(String::from));
    }

    #[test]
    fn a_folder_inside_a_granted_one_is_left_to_inherit() {
        let r = |p: &str, write| Root { path: PathBuf::from(p), write };
        let roots = [r("/y/work", true), r("/y/models", true), r("/y/models/loras", true), r("/y/models/bin", false), r("/elsewhere/video", true)];
        let kept: Vec<_> = outermost(&roots).into_iter().map(|r| r.path.to_str().unwrap()).collect();
        assert_eq!(kept, ["/y/work", "/y/models", "/elsewhere/video"]);
        // A read grant above doesn't cover a folder that needs writing.
        let roots = [r("/y/bin", false), r("/y/bin/out", true)];
        assert_eq!(outermost(&roots).len(), 2);
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::imp::{launch, null_stdio};
    use super::Probe;
    use std::ffi::OsString;
    use std::path::PathBuf;

    fn system32(exe: &str) -> PathBuf {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
            .join("System32")
            .join(exe)
    }

    fn args(a: &[&str]) -> Vec<OsString> {
        a.iter().map(OsString::from).collect()
    }

    /// The Linux test's twin: curl to a listener on loopback connects
    /// unconfined and gets nowhere from inside the container.
    #[test]
    fn a_confined_child_cannot_connect() {
        let curl = system32("curl.exe");
        if !curl.is_file() {
            eprintln!("skipped: no curl.exe to try a connection with");
            return;
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/", listener.local_addr().unwrap().port());
        let a = args(&["-s", "-o", "NUL", "--connect-timeout", "2", "--max-time", "3", &url]);
        listener.set_nonblocking(true).unwrap();

        let _ = std::process::Command::new(&curl).args(&a).status().unwrap();
        assert!(listener.accept().is_ok(), "the unconfined connect should arrive");
        launch(&curl, &a, null_stdio().unwrap().handles()).unwrap();
        assert!(listener.accept().is_err(), "the confined connect must not arrive");
        assert_eq!(super::probe(), Some(Ok(Probe::Held)));
    }

    /// A confined child still runs, and its exit code comes back.
    #[test]
    fn a_confined_child_runs_and_reports_its_exit_code() {
        let nul = null_stdio().unwrap();
        assert_eq!(launch(&system32("cmd.exe"), &args(&["/c", "exit 3"]), nul.handles()), Ok(3));
        assert_eq!(launch(&system32("cmd.exe"), &args(&["/c", "echo from inside"]), nul.handles()), Ok(0));
    }
}
