//! libmpv 연결.
//!
//! 빌드할 때 링크하지 않고, 실행할 때 exe 옆의 libmpv-2.dll을 불러 필요한 함수만 꺼낸다.
//! 그래서 DLL이 없어도 빌드는 되고, 실행 중에 없으면 안내 창을 띄울 수 있다.
//! 함수·구조체 모양은 mpv의 include/mpv/client.h를 그대로 옮겼다.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;

use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
use windows::core::{HSTRING, PCSTR};

pub const DLL: &str = "libmpv-2.dll";

#[repr(C)]
pub struct RawHandle {
    _p: [u8; 0],
}

// mpv_format
pub const FORMAT_STRING: c_int = 1;
pub const FORMAT_FLAG: c_int = 3;
pub const FORMAT_INT64: c_int = 4;
pub const FORMAT_DOUBLE: c_int = 5;

// mpv_event_id (필요한 것만)
pub const EVENT_NONE: c_int = 0;
pub const EVENT_SHUTDOWN: c_int = 1;
pub const EVENT_PROPERTY_CHANGE: c_int = 22;

#[repr(C)]
pub struct Event {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct EventProperty {
    pub name: *const c_char,
    pub format: c_int,
    pub data: *mut c_void,
}

type WakeupFn = unsafe extern "C" fn(*mut c_void);

struct Api {
    create: unsafe extern "C" fn() -> *mut RawHandle,
    initialize: unsafe extern "C" fn(*mut RawHandle) -> c_int,
    terminate_destroy: unsafe extern "C" fn(*mut RawHandle),
    set_option_string: unsafe extern "C" fn(*mut RawHandle, *const c_char, *const c_char) -> c_int,
    command: unsafe extern "C" fn(*mut RawHandle, *mut *const c_char) -> c_int,
    command_async: unsafe extern "C" fn(*mut RawHandle, u64, *mut *const c_char) -> c_int,
    get_property: unsafe extern "C" fn(*mut RawHandle, *const c_char, c_int, *mut c_void) -> c_int,
    get_property_string: unsafe extern "C" fn(*mut RawHandle, *const c_char) -> *mut c_char,
    free: unsafe extern "C" fn(*mut c_void),
    observe_property: unsafe extern "C" fn(*mut RawHandle, u64, *const c_char, c_int) -> c_int,
    wait_event: unsafe extern "C" fn(*mut RawHandle, f64) -> *mut Event,
    set_wakeup_callback: unsafe extern "C" fn(*mut RawHandle, Option<WakeupFn>, *mut c_void),
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
}

impl Api {
    fn load(dll: &Path) -> Result<Api, String> {
        unsafe {
            // ALTERED_SEARCH_PATH: DLL이 또 다른 DLL을 찾을 때 exe 폴더가 아니라 DLL 폴더부터 본다
            let lib = LoadLibraryExW(&HSTRING::from(dll.as_os_str()), None, LOAD_WITH_ALTERED_SEARCH_PATH)
                .map_err(|e| format!("{}을(를) 불러오지 못했어요.\n{}\n\n{}", DLL, dll.display(), e.message()))?;
            macro_rules! f {
                ($name:literal) => {{
                    let p = GetProcAddress(lib, PCSTR(concat!($name, "\0").as_ptr()))
                        .ok_or_else(|| format!("{}에 {} 함수가 없어요 (DLL 버전 확인 필요)", DLL, $name))?;
                    std::mem::transmute(p)
                }};
            }
            Ok(Api {
                create: f!("mpv_create"),
                initialize: f!("mpv_initialize"),
                terminate_destroy: f!("mpv_terminate_destroy"),
                set_option_string: f!("mpv_set_option_string"),
                command: f!("mpv_command"),
                command_async: f!("mpv_command_async"),
                get_property: f!("mpv_get_property"),
                get_property_string: f!("mpv_get_property_string"),
                free: f!("mpv_free"),
                observe_property: f!("mpv_observe_property"),
                wait_event: f!("mpv_wait_event"),
                set_wakeup_callback: f!("mpv_set_wakeup_callback"),
                error_string: f!("mpv_error_string"),
            })
        }
    }
}

pub struct Mpv {
    api: Api,
    h: *mut RawHandle,
}

/// 다른 스레드에서 mpv_terminate_destroy를 부르기 위한 포장. mpv 핸들은 스레드 안전하다.
pub struct Destroyer {
    f: unsafe extern "C" fn(*mut RawHandle),
    h: *mut RawHandle,
}
unsafe impl Send for Destroyer {}
impl Destroyer {
    pub fn run(self) {
        unsafe { (self.f)(self.h) }
    }
}

fn cstr(s: &str) -> CString {
    // 경로·명령에 NUL이 들어갈 일은 없지만, 들어오면 그 앞까지만 쓴다
    CString::new(s.split('\0').next().unwrap_or("")).unwrap()
}

impl Mpv {
    /// DLL을 불러 mpv 핸들을 만든다 (아직 initialize 전).
    pub fn create(dll: &Path) -> Result<Mpv, String> {
        let api = Api::load(dll)?;
        let h = unsafe { (api.create)() };
        if h.is_null() {
            return Err("mpv_create 실패".into());
        }
        Ok(Mpv { api, h })
    }

    fn err(&self, code: c_int) -> String {
        unsafe { CStr::from_ptr((self.api.error_string)(code)).to_string_lossy().into_owned() }
    }

    fn check(&self, what: &str, code: c_int) -> Result<(), String> {
        if code < 0 { Err(format!("{what}: {}", self.err(code))) } else { Ok(()) }
    }

    pub fn set_option(&self, name: &str, value: &str) -> Result<(), String> {
        let code = unsafe { (self.api.set_option_string)(self.h, cstr(name).as_ptr(), cstr(value).as_ptr()) };
        self.check(&format!("옵션 {name}={value}"), code)
    }

    pub fn initialize(&self) -> Result<(), String> {
        let code = unsafe { (self.api.initialize)(self.h) };
        self.check("mpv_initialize", code)
    }

    pub fn command(&self, args: &[&str]) -> Result<(), String> {
        let owned: Vec<CString> = args.iter().map(|a| cstr(a)).collect();
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        let code = unsafe { (self.api.command)(self.h, ptrs.as_mut_ptr()) };
        self.check(&format!("명령 {}", args.join(" ")), code)
    }

    /// 결과를 기다리지 않는 명령. 입력 전달처럼 자주 보내는 것에 쓴다 — mpv가 탐색 등으로
    /// 바쁠 때 UI 스레드가 멈추지 않게. (인자는 호출 안에서 복사되므로 바로 버려도 된다)
    pub fn command_async(&self, args: &[&str]) {
        let owned: Vec<CString> = args.iter().map(|a| cstr(a)).collect();
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        unsafe { (self.api.command_async)(self.h, 0, ptrs.as_mut_ptr()) };
    }

    pub fn get_f64(&self, name: &str) -> Option<f64> {
        let mut v = 0f64;
        let code = unsafe { (self.api.get_property)(self.h, cstr(name).as_ptr(), FORMAT_DOUBLE, &mut v as *mut f64 as *mut c_void) };
        (code >= 0).then_some(v)
    }

    pub fn get_string(&self, name: &str) -> Option<String> {
        unsafe {
            let p = (self.api.get_property_string)(self.h, cstr(name).as_ptr());
            if p.is_null() {
                return None;
            }
            let s = CStr::from_ptr(p).to_string_lossy().into_owned();
            (self.api.free)(p as *mut c_void);
            Some(s)
        }
    }

    pub fn observe(&self, id: u64, name: &str, format: c_int) {
        unsafe { (self.api.observe_property)(self.h, id, cstr(name).as_ptr(), format) };
    }

    /// 이벤트가 생기면 mpv 스레드에서 불린다. 여기서는 창에 메시지만 보내야 한다.
    pub fn set_wakeup(&self, cb: WakeupFn, data: *mut c_void) {
        unsafe { (self.api.set_wakeup_callback)(self.h, Some(cb), data) };
    }

    /// 쌓인 이벤트 하나를 꺼낸다 (기다리지 않음). 없으면 None.
    /// 돌려준 참조는 다음 next_event 호출 전까지만 유효하다.
    pub fn next_event(&self) -> Option<&Event> {
        let e = unsafe { &*(self.api.wait_event)(self.h, 0.0) };
        (e.event_id != EVENT_NONE).then_some(e)
    }

    /// 핸들을 넘겨 받아 다른 스레드에서 종료하게 한다 (종료 중 mpv가 창 메시지를 보낼 수 있어서
    /// UI 스레드에서 막혀 기다리면 서로 기다리다 멈출 수 있다).
    pub fn into_destroyer(self) -> Destroyer {
        Destroyer { f: self.api.terminate_destroy, h: self.h }
    }
}

/// PROPERTY_CHANGE 이벤트의 값 읽기
pub unsafe fn prop_flag(p: &EventProperty) -> Option<bool> {
    (p.format == FORMAT_FLAG && !p.data.is_null()).then(|| unsafe { *(p.data as *const c_int) != 0 })
}

pub unsafe fn prop_i64(p: &EventProperty) -> Option<i64> {
    (p.format == FORMAT_INT64 && !p.data.is_null()).then(|| unsafe { *(p.data as *const i64) })
}

pub unsafe fn prop_f64(p: &EventProperty) -> Option<f64> {
    (p.format == FORMAT_DOUBLE && !p.data.is_null()).then(|| unsafe { *(p.data as *const f64) })
}

pub unsafe fn prop_string(p: &EventProperty) -> Option<String> {
    if p.format != FORMAT_STRING || p.data.is_null() {
        return None;
    }
    let s = unsafe { *(p.data as *const *const c_char) };
    (!s.is_null()).then(|| unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned())
}
