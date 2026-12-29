use std::{
    cell::UnsafeCell,
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr::{null, null_mut},
    time::Duration,
};
use windows_sys::{
    Win32::{
        Devices::{DeviceAndDriverInstallation::*, HumanInterfaceDevice::*, Properties::*},
        Foundation::*,
        Storage::FileSystem::*,
        System::{IO::*, Threading::*},
    },
    core::GUID,
};

pub fn wide(text: &str) -> Vec<u16> {
    std::ffi::OsStr::new(text)
        .encode_wide()
        .chain([0])
        .collect()
}

pub struct Event(OwnedHandle);
impl Event {
    pub fn new(manual: bool) -> io::Result<Self> {
        unsafe {
            let raw = CreateEventW(null(), manual.into(), 0, null());
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(OwnedHandle::from_raw_handle(raw)))
        }
    }
    pub fn raw(&self) -> HANDLE {
        self.0.as_raw_handle()
    }
    pub fn signal(&self) {
        unsafe {
            SetEvent(self.raw());
        }
    }
}

pub fn wait(handles: &[HANDLE], timeout: Duration) -> io::Result<Option<usize>> {
    let ms = timeout
        .as_nanos()
        .div_ceil(1_000_000)
        .min(u128::from(INFINITE - 1)) as u32;
    match unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, ms) } {
        WAIT_TIMEOUT => Ok(None),
        x if x < handles.len() as u32 => Ok(Some(x as usize)),
        _ => Err(io::Error::last_os_error()),
    }
}

// One outstanding read for each report size. Windows owns the contents of these
// pinned allocations until GetOverlappedResult returns, including during teardown.
struct Endpoint {
    file: File,
    read_event: Event,
    write_event: Event,
    read: Box<UnsafeCell<OVERLAPPED>>,
    data: Box<UnsafeCell<[u8; 20]>>,
    pending: bool,
    input_len: u32,
    output_len: u32,
}

impl Endpoint {
    fn open(file: File, caps: HIDP_CAPS) -> io::Result<Self> {
        if caps.InputReportByteLength > 20 || caps.OutputReportByteLength > 20 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut ep = Self {
            file,
            read_event: Event::new(true)?,
            write_event: Event::new(true)?,
            read: Box::new(UnsafeCell::new(OVERLAPPED::default())),
            data: Box::new(UnsafeCell::new([0; 20])),
            pending: false,
            input_len: caps.InputReportByteLength.into(),
            output_len: caps.OutputReportByteLength.into(),
        };
        ep.start()?;
        Ok(ep)
    }

    fn start(&mut self) -> io::Result<()> {
        debug_assert!(!self.pending);
        unsafe {
            let op = self.read.get();
            *op = OVERLAPPED {
                hEvent: self.read_event.raw(),
                ..Default::default()
            };
            if ReadFile(
                self.file.as_raw_handle(),
                self.data.get().cast(),
                self.input_len,
                null_mut(),
                op,
            ) == 0
                && GetLastError() != ERROR_IO_PENDING
            {
                return Err(io::Error::last_os_error());
            }
        }
        self.pending = true;
        Ok(())
    }

    fn finish(&mut self) -> io::Result<Vec<u8>> {
        let mut n = 0;
        unsafe {
            let ok = GetOverlappedResult(self.file.as_raw_handle(), self.read.get(), &mut n, 1);
            self.pending = false;
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            let report = (&*self.data.get())[..n as usize].to_vec();
            self.start()?;
            Ok(report)
        }
    }

    fn write(&self, bytes: &[u8]) -> io::Result<()> {
        if bytes.len() > self.output_len as usize {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut buf = [0; 20];
        buf[..bytes.len()].copy_from_slice(bytes);
        let mut op = OVERLAPPED {
            hEvent: self.write_event.raw(),
            ..Default::default()
        };
        let file = self.file.as_raw_handle();
        unsafe {
            if WriteFile(file, buf.as_ptr(), self.output_len, null_mut(), &mut op) == 0 {
                if GetLastError() != ERROR_IO_PENDING {
                    return Err(io::Error::last_os_error());
                }
                if WaitForSingleObject(op.hEvent, 500) != WAIT_OBJECT_0 {
                    cancel(file, &mut op);
                    return Err(io::ErrorKind::TimedOut.into());
                }
            }
            let mut n = 0;
            if GetOverlappedResult(file, &op, &mut n, 1) == 0 {
                return Err(io::Error::last_os_error());
            }
            if n != self.output_len {
                return Err(io::ErrorKind::WriteZero.into());
            }
        }
        Ok(())
    }
}

fn cancel(file: HANDLE, op: *mut OVERLAPPED) {
    unsafe {
        CancelIoEx(file, op);
        // Cancellation is asynchronous. Drain it before freeing the buffer or event.
        GetOverlappedResult(file, op, &mut 0, 1);
    }
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        if self.pending {
            cancel(self.file.as_raw_handle(), self.read.get());
        }
    }
}

pub struct Port {
    pub key: u128,
    endpoints: [Endpoint; 2],
}
impl Port {
    pub fn events(&self) -> [HANDLE; 2] {
        self.endpoints.each_ref().map(|ep| ep.read_event.raw())
    }
    pub fn send(&self, report: &[u8]) -> io::Result<()> {
        self.endpoints[usize::from(report.len() > 7)].write(report)
    }
    pub fn receive(&mut self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        match wait(&self.events(), timeout)? {
            Some(i) => self.endpoints[i].finish().map(Some),
            None => Ok(None),
        }
    }
}

// Short and long collections must belong to the same physical receiver.
fn container(path: &[u16]) -> Option<u128> {
    let mut instance = [0u16; 256];
    let mut ty = 0;
    let mut size = size_of_val(&instance) as u32;
    let mut node = 0;
    let mut id = 0u128;
    unsafe {
        if CM_Get_Device_Interface_PropertyW(
            path.as_ptr(),
            &DEVPKEY_Device_InstanceId,
            &mut ty,
            instance.as_mut_ptr().cast(),
            &mut size,
            0,
        ) != CR_SUCCESS
            || ty != DEVPROP_TYPE_STRING
            || !instance.contains(&0)
            || CM_Locate_DevNodeW(&mut node, instance.as_ptr(), 0) != CR_SUCCESS
        {
            return None;
        }
        size = 16;
        if CM_Get_DevNode_PropertyW(
            node,
            &DEVPKEY_Device_ContainerId,
            &mut ty,
            (&mut id as *mut u128).cast(),
            &mut size,
            0,
        ) != CR_SUCCESS
            || ty != DEVPROP_TYPE_GUID
            || id == 0
        {
            return None;
        }
    }
    Some(id)
}

fn inspect(path: &[u16]) -> Option<(u128, usize, File, HIDP_CAPS)> {
    let name = String::from_utf16(&path[..path.len() - 1]).ok()?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(FILE_FLAG_OVERLAPPED)
        .open(name)
        .ok()?;
    let mut caps = HIDP_CAPS::default();
    let mut attrs = HIDD_ATTRIBUTES {
        Size: size_of::<HIDD_ATTRIBUTES>() as u32,
        ..Default::default()
    };
    unsafe {
        let mut data = 0;
        if !HidD_GetAttributes(file.as_raw_handle(), &mut attrs)
            || attrs.VendorID != 0x046d
            || !HidD_GetPreparsedData(file.as_raw_handle(), &mut data)
        {
            return None;
        }
        let result = HidP_GetCaps(data, &mut caps);
        HidD_FreePreparsedData(data);
        if result != HIDP_STATUS_SUCCESS || caps.UsagePage < 0xff00 {
            return None;
        }
    }
    let index = match (
        caps.Usage,
        caps.InputReportByteLength,
        caps.OutputReportByteLength,
    ) {
        (1 | 0x301, 7, 7) => 0,
        (2 | 4 | 0x302, 20, 20) => 1,
        _ => return None,
    };
    Some((container(path)?, index, file, caps))
}

pub fn enumerate() -> io::Result<Vec<Port>> {
    let mut guid = GUID::default();
    unsafe {
        HidD_GetHidGuid(&mut guid);
    }
    let mut paths = Vec::new();
    for _ in 0..3 {
        let mut len = 0;
        unsafe {
            if CM_Get_Device_Interface_List_SizeW(&mut len, &guid, null(), 0) != CR_SUCCESS {
                return Err(io::Error::other("Could not count HID interfaces"));
            }
            paths.resize(len as usize, 0u16);
            match CM_Get_Device_Interface_ListW(&guid, null(), paths.as_mut_ptr(), len, 0) {
                CR_SUCCESS => break,
                CR_BUFFER_SMALL => paths.clear(),
                _ => return Err(io::Error::other("Could not list HID interfaces")),
            }
        }
    }
    if paths.is_empty() {
        return Err(io::Error::other("HID list changed during discovery"));
    }
    let mut groups = BTreeMap::new();
    for path in paths
        .split_inclusive(|c| *c == 0)
        .take_while(|s| s.len() > 1)
    {
        if let Some((id, i, file, caps)) = inspect(path) {
            let pair = groups.entry(id).or_insert([None, None]);
            if pair[i].is_none() {
                match Endpoint::open(file, caps) {
                    Ok(ep) => pair[i] = Some(ep),
                    Err(e) => crate::diagnostics::error(&format!(
                        "Opening HID++ endpoint {i} failed: {e}"
                    )),
                }
            }
        }
    }
    Ok(groups
        .into_iter()
        .filter_map(|(key, pair)| {
            let [Some(short), Some(long)] = pair else {
                return None;
            };
            Some(Port {
                key,
                endpoints: [short, long],
            })
        })
        .collect())
}
