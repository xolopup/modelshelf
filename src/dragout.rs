//! Dragging files out of the window. Windows doesn't tell a drag which app it is over, so every time an app asks for
//! the files, the window under the pointer tells who is asking: Resonite can get other files than the rest.
use anyhow::{Result, anyhow, bail};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowThreadProcessId, WindowFromPoint};
use windows::core::{BOOL, HRESULT, HSTRING, PWSTR, Ref, Result as Win, implement};

/// Programs whose window is Resonite: it shows its world in one of its own, older versions in the main one.
const RESONITE: [&str; 2] = ["renderite.renderer.exe", "resonite.exe"];
/// How long an app may wait for files that are still being made, while the pointer is over it and after the drop.
const OVER: Duration = Duration::from_secs(2);
const DROPPED: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum App {
    Resonite,
    /// this window
    Own,
    Other,
}

/// Gives the files for an app, waiting for them at most this long.
type Ask = Box<dyn Fn(App, Duration) -> Result<Vec<PathBuf>, String>>;

/// The program whose window is there.
fn program(at: POINT) -> Option<(u32, String)> {
    let mut id = 0;
    unsafe {
        GetWindowThreadProcessId(WindowFromPoint(at), Some(&mut id));
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id).ok()?;
        let (mut name, mut len) = ([0u16; 1024], 1024);
        let r = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(name.as_mut_ptr()), &mut len);
        let _ = CloseHandle(p);
        r.ok()?;
        let path = PathBuf::from(String::from_utf16_lossy(&name[..len as usize]));
        Some((id, path.file_name()?.to_string_lossy().to_lowercase()))
    }
}

fn app_of(id: u32, name: &str) -> App {
    match () {
        _ if id == std::process::id() => App::Own,
        _ if RESONITE.contains(&name) => App::Resonite,
        _ => App::Other,
    }
}

/// The app under the pointer.
fn under_pointer() -> App {
    let mut at = POINT::default();
    let found = unsafe { GetCursorPos(&mut at) }.ok().and_then(|_| program(at));
    found.map_or(App::Other, |(id, name)| app_of(id, &name))
}

/// What Explorer itself would hand over for these files.
fn shell_object(files: &[PathBuf]) -> Result<IDataObject> {
    let mut ids = Vec::new();
    for f in files {
        // the shell doesn't take \\?\ paths
        let path = dunce::canonicalize(f).map_err(|e| anyhow!("{}: {e}", f.display()))?;
        ids.push(unsafe { ILCreateFromPathW(&HSTRING::from(path.as_path())) }.cast_const());
    }
    let r = if ids.is_empty() || ids.iter().any(|i| i.is_null()) {
        Err(anyhow!("Windows doesn't know the file"))
    } else {
        unsafe { SHCreateShellItemArrayFromIDLists(&ids).and_then(|a| a.BindToHandler(None, &BHID_DataObject)) }.map_err(Into::into)
    };
    ids.iter().filter(|i| !i.is_null()).for_each(|i| unsafe { ILFree(Some(*i)) });
    r
}

struct Shared {
    ask: Ask,
    /// answers everything that is the same for all files, and keeps what Windows stores for the drag picture
    base: IDataObject,
    /// the formats Windows stored
    stored: RefCell<Vec<u16>>,
    made: RefCell<HashMap<App, IDataObject>>,
    /// where the button was let go
    dropped: Cell<Option<App>>,
    /// files were handed over after that
    taken: Cell<bool>,
    error: RefCell<Option<String>>,
    /// finds the app; tests say it themselves
    find: fn() -> App,
}

impl Shared {
    /// The object that answers for this format.
    fn object(&self, format: *const FORMATETC) -> Win<IDataObject> {
        let known = unsafe { format.as_ref() }.is_some_and(|f| self.stored.borrow().contains(&f.cfFormat));
        let app = self.dropped.get().unwrap_or_else(self.find);
        if known || app == App::Own {
            return Ok(self.base.clone());
        }
        if let Some(o) = self.made.borrow().get(&app) {
            return Ok(o.clone());
        }
        let wait = if self.dropped.get().is_some() { DROPPED } else { OVER };
        let files = (self.ask)(app, wait).and_then(|f| shell_object(&f).map_err(|e| format!("{e:#}")));
        *self.error.borrow_mut() = files.as_ref().err().cloned();
        let o = files.map_err(|_| windows::core::Error::from(E_FAIL))?;
        self.made.borrow_mut().insert(app, o.clone());
        Ok(o)
    }
}

#[implement(IDataObject)]
struct Data(Rc<Shared>);

#[implement(IDropSource)]
struct Source(Rc<Shared>);

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            return DRAGDROP_S_CANCEL;
        }
        if keys.contains(MK_LBUTTON) {
            return S_OK;
        }
        // from here on the pointer may go elsewhere
        self.0.dropped.set(Some((self.0.find)()));
        DRAGDROP_S_DROP
    }

    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

impl IDataObject_Impl for Data_Impl {
    fn GetData(&self, format: *const FORMATETC) -> Win<STGMEDIUM> {
        let r = unsafe { self.0.object(format)?.GetData(format) };
        if r.is_ok() && self.0.dropped.get().is_some() {
            self.0.taken.set(true);
        }
        r
    }

    fn GetDataHere(&self, format: *const FORMATETC, medium: *mut STGMEDIUM) -> Win<()> {
        unsafe { self.0.object(format)?.GetDataHere(format, medium) }
    }

    fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
        unsafe { self.0.base.QueryGetData(format) }
    }

    fn GetCanonicalFormatEtc(&self, format: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        unsafe { self.0.base.GetCanonicalFormatEtc(format, out) }
    }

    fn SetData(&self, format: *const FORMATETC, medium: *const STGMEDIUM, release: BOOL) -> Win<()> {
        unsafe { self.0.base.SetData(format, medium, release.as_bool())? };
        if let Some(f) = unsafe { format.as_ref() } {
            self.0.stored.borrow_mut().push(f.cfFormat);
        }
        Ok(())
    }

    fn EnumFormatEtc(&self, direction: u32) -> Win<IEnumFORMATETC> {
        unsafe { self.0.base.EnumFormatEtc(direction) }
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> Win<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _: u32) -> Win<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> Win<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

/// The picture that hangs on the pointer.
fn picture(file: &Path) -> Result<SHDRAGIMAGE> {
    let im = image::open(file)?.to_rgba8();
    let (w, h) = (im.width() as i32, im.height() as i32);
    let header = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        // from the top down
        biHeight: -h,
        biPlanes: 1,
        biBitCount: 32,
        ..Default::default()
    };
    let info = BITMAPINFO { bmiHeader: header, ..Default::default() };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let bitmap = unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)? };
    let to = unsafe { std::slice::from_raw_parts_mut(bits as *mut u8, im.as_raw().len()) };
    for (to, p) in to.chunks_exact_mut(4).zip(im.pixels()) {
        let c = |i: usize| (p[i] as u32 * p[3] as u32 / 255) as u8;
        to.copy_from_slice(&[c(2), c(1), c(0), p[3]]);
    }
    Ok(SHDRAGIMAGE { sizeDragImage: SIZE { cx: w, cy: h }, ptOffset: POINT::default(), hbmpDragImage: bitmap, crColorKey: COLORREF(0) })
}

/// Starts a copy drag and returns when it is over, with the app that took the files. None if none did.
/// `sample`: a file like those that `ask` will give.
pub fn start(sample: &[PathBuf], img: Option<&Path>, ask: impl Fn(App, Duration) -> Result<Vec<PathBuf>, String> + 'static) -> Result<Option<App>> {
    // winit has done this for its windows, once more does no harm
    unsafe { OleInitialize(None)? };
    let shared = shared(sample, Box::new(ask), under_pointer)?;
    let data: IDataObject = Data(shared.clone()).into();
    let source: IDropSource = Source(shared.clone()).into();
    if let Some(pic) = img.and_then(|p| picture(p).ok()) {
        unsafe {
            let helper = CoCreateInstance::<_, IDragSourceHelper>(&CLSID_DragDropHelper, None, CLSCTX_ALL);
            if helper.and_then(|h| h.InitializeFromBitmap(&pic, &data)).is_err() {
                let _ = DeleteObject(pic.hbmpDragImage.into());
            }
        }
    }
    let mut effect = DROPEFFECT_NONE;
    let r = unsafe { DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect) };
    r.ok()?;
    let app = shared.dropped.get().filter(|a| r == DRAGDROP_S_DROP && *a != App::Own);
    if let (Some(_), Some(e)) = (app, shared.error.borrow().as_ref()) {
        bail!("{e}");
    }
    Ok(app.filter(|_| effect != DROPEFFECT_NONE || shared.taken.get()))
}

fn shared(sample: &[PathBuf], ask: Ask, find: fn() -> App) -> Result<Rc<Shared>> {
    Ok(Rc::new(Shared {
        ask,
        base: shell_object(sample)?,
        stored: RefCell::default(),
        made: RefCell::default(),
        dropped: Cell::new(None),
        taken: Cell::new(false),
        error: RefCell::default(),
        find,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU8, Ordering};

    static NOW: AtomicU8 = AtomicU8::new(0);

    fn fake() -> App {
        [App::Own, App::Other, App::Resonite][NOW.load(Ordering::Relaxed) as usize]
    }

    fn at(app: App) {
        NOW.store([App::Own, App::Other, App::Resonite].iter().position(|a| *a == app).unwrap() as u8, Ordering::Relaxed);
    }

    fn hdrop(d: &IDataObject) -> Win<Vec<PathBuf>> {
        let f = FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
        unsafe {
            assert_eq!(d.QueryGetData(&f), S_OK);
            let mut m = d.GetData(&f)?;
            let drop = HDROP(m.u.hGlobal.0);
            let n = DragQueryFileW(drop, u32::MAX, None);
            let files = (0..n).map(|i| {
                let mut b = [0u16; 1024];
                let len = DragQueryFileW(drop, i, Some(&mut b)) as usize;
                PathBuf::from(String::from_utf16_lossy(&b[..len]))
            });
            let files = files.collect();
            ReleaseStgMedium(&mut m);
            Ok(files)
        }
    }

    /// Drops on a folder the way Explorer's window does, without a mouse.
    fn drop_on(folder: &Path, d: &IDataObject) {
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(folder), None).unwrap();
            let target: IDropTarget = item.BindToHandler(None, &BHID_SFUIObject).unwrap();
            let mut effect = DROPEFFECT_COPY;
            target.DragEnter(d, MK_LBUTTON, POINTL::default(), &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_COPY);
            target.Drop(d, MODIFIERKEYS_FLAGS(0), POINTL::default(), &mut effect).unwrap();
        }
    }

    #[test]
    fn every_app_gets_its_file() {
        unsafe { OleInitialize(None).unwrap() };
        let dir = std::env::temp_dir().join(format!("modelshelf-dragout-{}", std::process::id()));
        let to = dir.join("to");
        std::fs::create_dir_all(&to).unwrap();
        let dir = dunce::canonicalize(&dir).unwrap();
        let file = |n: &str| dir.join(n);
        for n in ["a.png", "a.gif", "a.resonitepackage"] {
            std::fs::write(file(n), n).unwrap();
        }
        let (png, gif, package) = (file("a.png"), file("a.gif"), file("a.resonitepackage"));
        let asked = Rc::new(Cell::new(0));
        let (g, p, n) = (gif.clone(), package.clone(), asked.clone());
        let ask = move |app: App, _: Duration| {
            n.set(n.get() + 1);
            Ok(vec![if app == App::Resonite { p.clone() } else { g.clone() }])
        };
        let s = shared(&[png.clone()], Box::new(ask), fake).unwrap();
        let data: IDataObject = Data(s.clone()).into();
        let source: IDropSource = Source(s.clone()).into();

        // over this window nothing is made
        at(App::Own);
        assert_eq!((hdrop(&data).unwrap(), asked.get()), (vec![png], 0));
        at(App::Other);
        assert_eq!(hdrop(&data).unwrap(), [gif.clone()]);
        at(App::Resonite);
        assert_eq!(hdrop(&data).unwrap(), [package.clone()]);
        at(App::Other);
        assert_eq!((hdrop(&data).unwrap(), asked.get()), (vec![gif], 2));

        // the picture of the drag is kept with it
        let im = dir.join("pic.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([9, 8, 7, 128])).save(&im).unwrap();
        let pic = picture(&im).unwrap();
        unsafe {
            let h: IDragSourceHelper = CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_ALL).unwrap();
            h.InitializeFromBitmap(&pic, &data).unwrap();
        }
        assert!(!s.stored.borrow().is_empty());

        // Explorer, which doesn't use the plain list of files but the shell's own
        unsafe { assert_eq!(source.QueryContinueDrag(false.into(), MK_LBUTTON), S_OK) };
        unsafe { assert_eq!(source.QueryContinueDrag(false.into(), MODIFIERKEYS_FLAGS(0)), DRAGDROP_S_DROP) };
        // the pointer moves on, the drop stays where it was
        at(App::Resonite);
        drop_on(&to, &data);
        let copied: Vec<_> = std::fs::read_dir(&to).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(copied, ["a.gif"]);
        assert_eq!(std::fs::read(to.join("a.gif")).unwrap(), b"a.gif");
        assert!(s.taken.get());

        // no file: the app gets none, and the reason is kept
        let s = shared(&[package], Box::new(|_, _| Err("broken".into())), || App::Other).unwrap();
        assert!(hdrop(&Data(s.clone()).into()).is_err());
        assert_eq!(s.error.borrow().as_deref(), Some("broken"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn knows_resonite() {
        assert_eq!(app_of(0, "renderite.renderer.exe"), App::Resonite);
        assert_eq!(app_of(0, "resonite.exe"), App::Resonite);
        assert_eq!(app_of(0, "explorer.exe"), App::Other);
        assert_eq!(app_of(std::process::id(), "modelshelf.exe"), App::Own);
    }
}
