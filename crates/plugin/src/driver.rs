use crate::store::Manifest;
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use serde::{Serialize, de::DeserializeOwned};
use std::{borrow::Cow, ffi::c_void, path::Path, sync::Arc};
use tokio::{
    sync::{Semaphore, mpsc, oneshot},
    task::JoinHandle,
};
use wirehub_core::*;

pub(crate) const ABI_MAJOR: u32 = 1;
pub(crate) const ABI_MINOR: u32 = 0;
const CAPACITY: usize = 256 * 1024;
const VALIDATE: u32 = 1;
const CONNECT: u32 = 2;
const BROWSE: u32 = 3;
const READ: u32 = 4;
const WRITE: u32 = 5;
const DISCONNECT: u32 = 6;

#[repr(C)]
#[derive(Clone, Copy)]
struct AbiHeader {
    size: u32,
    major: u32,
    minor: u32,
}

type Create = unsafe extern "C" fn() -> *mut c_void;
type Destroy = unsafe extern "C" fn(*mut c_void);
type Invoke =
    unsafe extern "C" fn(*mut c_void, u32, *const u8, usize, *mut u8, usize, *mut usize) -> i32;

#[repr(C)]
#[derive(Clone, Copy)]
struct Api {
    header: AbiHeader,
    create: Option<Create>,
    destroy: Option<Destroy>,
    invoke: Option<Invoke>,
}

struct Library {
    create: Create,
    destroy: Destroy,
    invoke: Invoke,
    _module: libloading::Library,
}

pub(crate) struct DynamicDriver {
    manifest: Manifest,
    library: Arc<Library>,
    permits: Arc<Semaphore>,
}

impl DynamicDriver {
    pub(crate) fn load(path: &Path, manifest: Manifest, permits: Arc<Semaphore>) -> Result<Self> {
        let path = path.canonicalize()?;
        // The user explicitly installs trusted libraries. The process and all function pointers
        // share its lifetime; ABI compatibility does not sandbox native code.
        let module = unsafe { open_library(&path) }.context("加载协议动态库失败")?;
        let table = unsafe {
            let entry =
                module.get::<unsafe extern "C" fn() -> *const Api>(b"wirehub_driver_v1\0")?;
            let table = entry();
            ensure!(!table.is_null(), "协议动态库未返回 API 表");
            let header = table.cast::<AbiHeader>().read();
            ensure!(
                header.size as usize >= std::mem::size_of::<Api>()
                    && header.major == ABI_MAJOR
                    && header.minor == manifest.abi_minor,
                "协议动态库 ABI 与清单不一致"
            );
            table.read()
        };
        let library = Library {
            create: table.create.context("协议动态库缺少 create")?,
            destroy: table.destroy.context("协议动态库缺少 destroy")?,
            invoke: table.invoke.context("协议动态库缺少 invoke")?,
            _module: module,
        };
        Ok(Self {
            manifest,
            library: Arc::new(library),
            permits,
        })
    }
}

#[cfg(windows)]
unsafe fn open_library(path: &Path) -> Result<libloading::Library, libloading::Error> {
    use libloading::os::windows::{
        LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, Library,
    };
    unsafe {
        Library::load_with_flags(
            path,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        )
    }
    .map(Into::into)
}

#[cfg(not(windows))]
unsafe fn open_library(path: &Path) -> Result<libloading::Library, libloading::Error> {
    unsafe { libloading::Library::new(path) }
}

impl ProtocolDriver for DynamicDriver {
    fn info(&self) -> DriverInfo {
        DriverInfo {
            key: self.manifest.id.clone().into(),
            name: self.manifest.name.clone().into(),
            writable: self.manifest.writable,
            subscriptions: false,
            parameters: &[],
        }
    }

    fn validate(&self, _: &Channel, device: &Device) -> Result<()> {
        ensure!(
            self.manifest.writable || device.tags().all(|tag| tag.access == Access::ReadOnly),
            "插件未声明写入能力"
        );
        Ok(())
    }

    fn session(&self, channel: &Channel, device: &Device) -> Box<dyn DriverSession> {
        let mut configuration = channel.clone();
        configuration.devices.clear();
        configuration.offline_backoff = None;
        let mut raw_device = Cow::Borrowed(device);
        if !device.scan_mode.is_periodic() {
            raw_device.to_mut().scan_mode = Default::default();
        }
        if device.tags().any(|tag| tag.scaling.is_some()) {
            for tag in raw_device
                .to_mut()
                .groups
                .iter_mut()
                .flat_map(|group| &mut group.tags)
            {
                tag.scaling = None;
            }
        }
        Box::new(Session {
            config: serde_json::to_vec(&(configuration, raw_device.as_ref())),
            worker: None,
            queue: None,
            connected: false,
            writable: self.manifest.writable,
            library: self.library.clone(),
            permits: self.permits.clone(),
            name: self.manifest.name.clone(),
        })
    }
}

fn raw_tag(tag: &Tag) -> Cow<'_, Tag> {
    // ABI 1.0 passes raw device configuration. The host applies engineering scaling.
    if tag.scaling.is_some() {
        let mut raw = tag.clone();
        raw.scaling = None;
        Cow::Owned(raw)
    } else {
        Cow::Borrowed(tag)
    }
}

type Job = (u32, Vec<u8>, oneshot::Sender<Result<Vec<u8>>>);

struct Session {
    config: serde_json::Result<Vec<u8>>,
    worker: Option<JoinHandle<()>>,
    queue: Option<mpsc::Sender<Job>>,
    connected: bool,
    writable: bool,
    library: Arc<Library>,
    permits: Arc<Semaphore>,
    name: String,
}

impl Session {
    async fn request<T: Serialize + Send, R: DeserializeOwned>(
        &self,
        op: u32,
        data: T,
    ) -> Result<R> {
        let bytes = serde_json::to_vec(&data)?;
        ensure!(bytes.len() <= CAPACITY, "插件请求超过 256 KiB");
        let queue = self.queue.as_ref().context("插件未连接")?;
        let (send, reply) = oneshot::channel();
        queue
            .try_send((op, bytes, send))
            .map_err(|_| anyhow::anyhow!("插件正忙或已退出"))?;
        Ok(serde_json::from_slice(
            &reply.await.context("插件未返回结果")??,
        )?)
    }
}

#[async_trait]
impl DriverSession for Session {
    async fn connect(&mut self) -> Result<()> {
        let config = self
            .config
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error}"))?
            .clone();
        ensure!(config.len() <= CAPACITY, "插件配置超过 256 KiB");
        let library = self.library.clone();
        let permit = self
            .permits
            .clone()
            .try_acquire_owned()
            .context("插件后台会话已达到上限（16）")?;
        let (send, ready) = oneshot::channel();
        let (queue, mut jobs) = mpsc::channel::<Job>(1);
        self.queue = Some(queue);
        self.worker = Some(tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let session = unsafe { (library.create)() };
            let Some(session) = std::ptr::NonNull::new(session) else {
                let _ = send.send(Err(anyhow::anyhow!("插件无法创建设备会话")));
                return;
            };
            let mut connection = Connection { session, library };
            let result = connection
                .call(VALIDATE, &config)
                .and_then(|_| connection.call(CONNECT, &config));
            let connected = result.is_ok();
            if send.send(result.map(|_| ())).is_ok() && connected {
                while let Some((op, input, reply)) = jobs.blocking_recv() {
                    if !reply.is_closed() {
                        let _ = reply.send(connection.call(op, &input));
                    }
                }
            }
            if connected {
                let _ = connection.call(DISCONNECT, b"null");
            }
        }));
        ready.await.context("插件连接任务异常结束")??;
        self.connected = true;
        Ok(())
    }

    async fn disconnect(&mut self) -> Result<()> {
        self.connected = false;
        self.queue.take();
        if let Some(worker) = self.worker.take() {
            worker.await?;
        }
        Ok(())
    }

    fn connected(&self) -> bool {
        self.connected && self.queue.as_ref().is_some_and(|queue| !queue.is_closed())
    }
    fn diagnostics(&self) -> String {
        format!("{} · 外部插件 ABI 1.0", self.name)
    }
    fn max_batch_size(&self) -> usize {
        128
    }

    async fn browse(&mut self) -> Result<Vec<String>> {
        self.request(BROWSE, ()).await
    }
    async fn read_batch(&mut self, tags: &[&Tag]) -> Result<Vec<TagRead>> {
        let configurations: Vec<_> = tags.iter().map(|tag| raw_tag(tag)).collect();
        self.request(READ, configurations).await
    }

    async fn write(&mut self, tag: &Tag, value: Value) -> Result<()> {
        if !self.writable || tag.access != Access::ReadWrite || value.data_type() != tag.data_type {
            return Err(WriteRejected("插件或 Tag 为只读，或数值类型不匹配".into()).into());
        }
        self.request(WRITE, (raw_tag(tag), value)).await
    }
}

struct Connection {
    session: std::ptr::NonNull<c_void>,
    library: Arc<Library>,
}

impl Connection {
    fn call(&mut self, op: u32, input: &[u8]) -> Result<Vec<u8>> {
        let mut output = vec![0u8; CAPACITY];
        let mut length = 0;
        // The buffers are valid for the duration of the call and released by the host.
        let status = unsafe {
            (self.library.invoke)(
                self.session.as_ptr(),
                op,
                input.as_ptr(),
                input.len(),
                output.as_mut_ptr(),
                output.len(),
                &mut length,
            )
        };
        ensure!(length <= output.len(), "插件返回长度超过可用缓冲区");
        output.truncate(length);
        if status != 0 {
            let detail = String::from_utf8_lossy(&output);
            if status == 2 && op == WRITE {
                return Err(WriteRejected(detail.into_owned()).into());
            }
            anyhow::bail!("插件操作 {op} 失败（{status}）· {detail}");
        }
        Ok(output)
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // The handle was created on this worker and is never moved to another thread.
        unsafe {
            (self.library.destroy)(self.session.as_ptr());
        }
    }
}
