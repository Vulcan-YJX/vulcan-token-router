use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    fs::{self, OpenOptions},
    net::{Ipv4Addr, TcpListener},
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};

const DEFAULT_PORT: u16 = 17864;
const HELP: &str = "Vulcan Token Router

  vulcan-token-router                   启动后台服务并打开桌面窗口
  vulcan-token-router --background      在后台启动，不打开窗口
  vulcan-token-router --serve           前台运行（Ctrl+C 停止）
  vulcan-token-router --stop            停止已运行的实例
  vulcan-token-router --reload-pricing  从 pricing.json 重新加载计价规则
  vulcan-token-router --data-dir        打印本机数据目录
  vulcan-token-router --port PORT       使用指定端口（默认 17864，可与上述参数组合）";

pub fn run() -> Result<()> {
    let mut port = DEFAULT_PORT;
    let mut mode = "open";
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => {
                port = args
                    .next()
                    .context("--port 需要端口号")?
                    .parse()
                    .context("端口号无效")?;
                ensure!(port > 0, "端口不能为 0");
            }
            "--serve" | "--background" | "--stop" | "--data-dir" | "--reload-pricing"
                if mode == "open" =>
            {
                mode = match arg.as_str() {
                    "--serve" => "serve",
                    "--background" => "background",
                    "--stop" => "stop",
                    "--reload-pricing" => "reload-pricing",
                    _ => "dir",
                };
            }
            "--help" | "-h" => {
                println!("{HELP}");
                return Ok(());
            }
            "--version" | "-V" => {
                println!("Vulcan Token Router {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            _ => bail!("不支持的或冲突的参数：{arg}\n{HELP}"),
        }
    }
    let dir = data_dir()?;
    if mode == "dir" {
        println!("{}", dir.display());
        return Ok(());
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    if mode == "stop" {
        return rt.block_on(stop_running(port, &dir));
    }
    if mode == "reload-pricing" {
        let result = rt.block_on(async {
            let (http, keys) = connect(port, &dir).await?;
            let data = http
                .post(format!("http://127.0.0.1:{port}/admin/pricing"))
                .bearer_auth(keys.admin)
                .send()
                .await?
                .error_for_status()?
                .json::<serde_json::Value>()
                .await?;
            if let Some(error) = data["error"].as_str() {
                bail!("重新加载失败，仍使用原有规则：{error}");
            }
            Ok(data["rules"]
                .as_array()
                .context("后台返回了无效的计价规则")?
                .len())
        })?;
        println!("计价规则已重新加载：{result} 条");
        return Ok(());
    }
    if mode == "serve" {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .with_context(|| format!("无法绑定 127.0.0.1:{port}"))?;
        listener.set_nonblocking(true)?;
        init_dir(&dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("instance.lock"))?;
        lock.try_lock()
            .context("此数据目录已由另一个 Vulcan 实例使用")?;
        return rt.block_on(crate::server::serve(listener, dir));
    }
    if mode == "open" {
        // Finder normally reuses an app instance, but launching a second copy
        // (for example from the DMG) can bypass that behavior.
        #[cfg(target_os = "macos")]
        let _desktop_lock = {
            init_dir(&dir)?;
            let lock = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(dir.join("desktop-instance.lock"))?;
            match lock.try_lock() {
                Ok(()) => lock,
                Err(fs::TryLockError::WouldBlock) => return Ok(()),
                Err(err) => return Err(err).context("无法锁定桌面实例"),
            }
        };
        return crate::desktop::run(port, dir, rt);
    }
    rt.block_on(async {
        ensure_running(port, &dir).await?;
        if autostart_enabled().unwrap_or(false) {
            crate::desktop::run_login_profile(port, dir).await?;
        }
        Ok(())
    })
}

fn service_executable() -> Result<PathBuf> {
    let exe = env::current_exe()?;
    #[cfg(target_os = "macos")]
    if let Some(macos) = exe.parent().filter(|path| path.ends_with("Contents/MacOS"))
        && let Some(contents) = macos.parent()
        && contents.join("Info.plist").is_file()
    {
        // Do not launch the app bundle's registered GUI executable as a daemon.
        let helper = contents.join("Helpers/vulcan-token-router-service");
        ensure!(helper.is_file(), "应用缺少后台服务程序，请重新安装");
        return Ok(helper);
    }
    Ok(exe)
}

pub async fn ensure_running(port: u16, dir: &std::path::Path) -> Result<()> {
    if connect(port, dir).await.is_ok() {
        return Ok(());
    }
    init_dir(dir)?;
    let file = OpenOptions::new()
        .append(true)
        .create(true)
        .open(dir.join("router.log"))?;
    let mut cmd = Command::new(service_executable()?);
    cmd.arg("--serve")
        .arg("--port")
        .arg(port.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(file);
    detach(&mut cmd);
    let mut child = cmd.spawn().context("无法启动后台服务")?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        if connect(port, dir).await.is_ok() {
            // Reap the detached child if it eventually exits while this process is still alive.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(());
        }
        if child.try_wait()?.is_some() || tokio::time::Instant::now() >= deadline {
            bail!(
                "后台服务未能启动，请查看 {}",
                dir.join("router.log").display()
            );
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
}

pub(crate) fn init_dir(path: &std::path::Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(path)?;
        ensure!(
            fs::metadata(path)?.permissions().mode() & 0o077 == 0,
            "数据目录必须仅对当前用户开放（chmod 700 {}）",
            path.display()
        );
    }
    #[cfg(not(unix))]
    fs::create_dir_all(path)?;
    Ok(())
}
fn read_keys(dir: &std::path::Path) -> Result<crate::config::Credentials> {
    Ok(serde_json::from_slice(&fs::read(dir.join("keys.json"))?)?)
}
fn local_http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(45))
        .build()?)
}
pub async fn connect(
    port: u16,
    dir: &std::path::Path,
) -> Result<(reqwest::Client, crate::config::Credentials)> {
    let keys = read_keys(dir).context("未找到正在运行的 Vulcan 实例")?;
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let http = local_http()?;
    let answer = http
        .get(format!("http://127.0.0.1:{port}/identity/{nonce}"))
        .timeout(Duration::from_millis(850))
        .send()
        .await
        .context("无法连接后台服务")?
        .error_for_status()?;
    // Never pass the admin key to an unrelated process occupying the same port.
    ensure!(
        answer.content_length() == Some(64)
            && crate::server::token_matches(
                Some(&answer.text().await?),
                &crate::server::proof(&keys.admin, &nonce)
            ),
        "本机端口上的实例未通过身份验证"
    );
    Ok((http, keys))
}
async fn stop_running(port: u16, dir: &std::path::Path) -> Result<()> {
    let (http, keys) = connect(port, dir).await?;
    http.post(format!("http://127.0.0.1:{port}/admin/stop"))
        .bearer_auth(keys.admin)
        .send()
        .await?
        .error_for_status()?;
    Ok(())
}

fn detach(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and no application state is touched here.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x00000008 | 0x00000200); // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
    }
}

pub(crate) fn home() -> Option<PathBuf> {
    env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}
fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}
fn data_dir() -> Result<PathBuf> {
    if let Some(path) = env::var_os("VULCAN_DATA_DIR") {
        let path = PathBuf::from(path);
        ensure!(path.is_absolute(), "VULCAN_DATA_DIR 必须是绝对路径");
        return Ok(path);
    }
    #[cfg(target_os = "linux")]
    let dir = env_path("XDG_DATA_HOME")
        .or_else(|| home().map(|p| p.join(".local/share")))
        .map(|p| p.join("vulcan-token-router"));
    #[cfg(target_os = "macos")]
    let dir = home().map(|p| p.join("Library/Application Support/Vulcan Token Router"));
    #[cfg(windows)]
    let dir = env_path("LOCALAPPDATA")
        .or_else(|| home().map(|p| p.join("AppData/Local")))
        .map(|p| p.join("VulcanTokenRouter"));
    dir.context("找不到用户的数据目录")
}

pub fn open_data_dir(dir: &std::path::Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    let mut cmd = Command::new("xdg-open");
    #[cfg(target_os = "macos")]
    let mut cmd = Command::new("/usr/bin/open");
    #[cfg(windows)]
    let mut cmd = Command::new("explorer.exe");
    let mut child = cmd
        .arg(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("无法打开数据目录")?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(not(windows))]
fn startup_file() -> Result<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        Ok(env_path("XDG_CONFIG_HOME")
            .or_else(|| home().map(|p| p.join(".config")))
            .context("无法定位 XDG 配置目录")?
            .join("autostart/vulcan-token-router.desktop"))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(home()
            .context("无法定位用户目录")?
            .join("Library/LaunchAgents/io.vulcan.token-router.plist"))
    }
}

pub fn autostart_enabled() -> Result<bool> {
    ensure!(
        env::var_os("VULCAN_DATA_DIR").is_none(),
        "自定义数据目录下不注册自启动"
    );
    #[cfg(not(windows))]
    {
        Ok(startup_file()?.try_exists()?)
    }
    #[cfg(windows)]
    {
        let output = registry()
            .args(["query", RUN_KEY, "/v", RUN_VALUE])
            .output()?;
        Ok(output.status.success())
    }
}

pub fn set_autostart(enable: bool, port: u16) -> Result<()> {
    let registered = autostart_enabled()?;
    if !enable && !registered {
        return Ok(());
    }
    let exe = env::current_exe()?;
    let executable = exe.to_str().context("程序路径不是有效 Unicode")?;
    ensure!(
        !executable.chars().any(char::is_control),
        "程序路径含控制字符"
    );
    #[cfg(target_os = "linux")]
    {
        let path = startup_file()?;
        if !enable {
            fs::remove_file(path)?;
            return Ok(());
        }
        // Exec has two escape layers: desktop file string decoding, then Exec argument decoding.
        let mut exec = String::new();
        for c in executable.chars() {
            if c == '%' {
                exec.push_str("%%");
                continue;
            }
            if matches!(c, '\\' | '"' | '`' | '$') {
                exec.push('\\');
            }
            exec.push(c);
        }
        let exec = exec.replace('\\', "\\\\");
        write_startup(
            &path,
            &format!(
                "[Desktop Entry]\nType=Application\nName=Vulcan Token Router\nExec=\"{exec}\" --background --port {port}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
            ),
        )?;
    }
    #[cfg(target_os = "macos")]
    {
        let path = startup_file()?;
        if !enable {
            fs::remove_file(path)?;
            return Ok(());
        }
        let escape = |s: &str| {
            s.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .replace('"', "&quot;")
                .replace('\'', "&apos;")
        };
        write_startup(
            &path,
            &format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>io.vulcan.token-router</string>
<key>ProgramArguments</key><array><string>{}</string><string>--background</string><string>--port</string><string>{port}</string></array>
<key>RunAtLoad</key><true/>
<key>StandardErrorPath</key><string>{}</string>
</dict></plist>
"#,
                escape(executable),
                escape(&data_dir()?.join("router.log").to_string_lossy())
            ),
        )?;
    }
    #[cfg(windows)]
    {
        let status = if enable {
            let command = format!("\"{executable}\" --background --port {port}");
            registry()
                .args([
                    "add", RUN_KEY, "/v", RUN_VALUE, "/t", "REG_SZ", "/d", &command, "/f",
                ])
                .status()?
        } else {
            registry()
                .args(["delete", RUN_KEY, "/v", RUN_VALUE, "/f"])
                .status()?
        };
        ensure!(status.success(), "无法更新当前用户的注册表 Run 项");
    }
    Ok(())
}
#[cfg(not(windows))]
fn write_startup(path: &std::path::Path, content: &str) -> Result<()> {
    use std::io::Write;
    let parent = path.parent().context("自启动文件缺少目录")?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(content.as_bytes())?;
    file.persist(path)?;
    Ok(())
}
#[cfg(windows)]
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const RUN_VALUE: &str = "VulcanTokenRouter";
#[cfg(windows)]
fn registry() -> Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new("reg.exe");
    cmd.creation_flags(0x08000000);
    cmd
}
