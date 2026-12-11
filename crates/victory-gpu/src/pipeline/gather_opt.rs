//! Additional DXIL compiler passes for measured shader bottlenecks.
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use victory_shader::{Container, DxilProgram, FourCC, ShaderKind, emit::validator::Validator};
use windows::Win32::Graphics::Direct3D::Dxc::*;
use windows::core::{GUID, HRESULT, Interface, w};
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

type Factory = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
struct Library(HMODULE);
impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            FreeLibrary(self.0);
        }
    }
}

fn create<T: Interface>(factory: Factory, class: &GUID) -> Option<T> {
    let mut object = std::ptr::null_mut();
    unsafe {
        factory(class, &T::IID, &mut object).ok().ok()?;
        if object.is_null() {
            return None;
        }
        Some(T::from_raw(object))
    }
}

fn bitcode(container: &[u8]) -> Option<&[u8]> {
    let container = Container::parse(container).ok()?;
    Some(DxilProgram::parse(container.part(FourCC::DXIL)?.data).ok()?.bitcode)
}

pub(super) fn different_bitcode(original: &[u8], candidate: &[u8]) -> bool {
    bitcode(original).zip(bitcode(candidate)).is_some_and(|(a, b)| a != b)
}

pub(crate) fn compile(original: &[u8]) -> Option<Vec<u8>> {
    compile_with_interface_check(original, false)
}

pub(super) fn compile_render(original: &[u8]) -> Option<Vec<u8>> {
    compile_with_interface_check(original, true)
}

fn same_render_interface(original: &[u8], canonical: &[u8], candidate: &[u8]) -> Option<()> {
    let original = Container::parse(original).ok()?;
    let canonical = Container::parse(canonical).ok()?;
    let candidate = Container::parse(candidate).ok()?;
    let before = DxilProgram::parse(original.part(FourCC::DXIL)?.data).ok()?;
    let after = DxilProgram::parse(candidate.part(FourCC::DXIL)?.data).ok()?;
    if !matches!(before.kind, ShaderKind::Pixel | ShaderKind::Mesh)
        || before.kind != after.kind || before.shader_model != after.shader_model
        || before.dxil_version != after.dxil_version || before.bitcode == after.bitcode
        || !before.is_standard_layout() || !after.is_standard_layout()
        || [&original, &canonical, &candidate].iter().any(|c| c.part(FourCC::RTS0).is_some())
    {
        return None;
    }
    // Compare DXC's own serialization of both modules. The original emitter
    // can share semantic strings and include an empty primitive signature.
    canonical.part(FourCC::PSV0)?;
    for part in [FourCC::SFI0, FourCC::ISG1, FourCC::OSG1, FourCC::PSG1, FourCC::PSV0] {
        if canonical.part(part).map(|p| p.data) != candidate.part(part).map(|p| p.data) {
            return None;
        }
    }
    Some(())
}

fn compile_with_interface_check(original: &[u8], check: bool) -> Option<Vec<u8>> {
    let bitcode = bitcode(original)?;
    let validator_path = Validator::default_path()?;
    let compiler = validator_path
        .with_file_name("dxcompiler.dll")
        .canonicalize()
        .ok()?;
    let path: Vec<_> = compiler.as_os_str().encode_wide().chain(Some(0)).collect();
    // The SDK module remains loaded until its interfaces and output blobs drop.
    unsafe {
        let module = LoadLibraryExW(
            path.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if module.is_null() {
            return None;
        }
        let library = Library(module);
        let symbol = GetProcAddress(library.0, c"DxcCreateInstance".as_ptr().cast())?;
        let factory = std::mem::transmute::<unsafe extern "system" fn() -> isize, Factory>(symbol);
        let utils: IDxcUtils = create(factory, &CLSID_DxcUtils)?;
        let optimizer: IDxcOptimizer = create(factory, &CLSID_DxcOptimizer)?;
        let assembler: IDxcAssembler = create(factory, &CLSID_DxcAssembler)?;
        let input = utils
            .CreateBlobFromPinned(
                bitcode.as_ptr().cast(),
                bitcode.len().try_into().ok()?,
                DXC_CP_ACP,
            )
            .ok()?;
        let passes = [
            w!("-opt-mod-passes"),
            w!("-instcombine"),
            w!("-simplifycfg"),
            w!("-early-cse"),
            w!("-gvn"),
            w!("-adce"),
            w!("-simplifycfg"),
            w!("-globaldce"),
        ];
        let mut module = None;
        optimizer
            .RunOptimizer(&input, &passes, &mut module, None)
            .ok()?;
        let assemble = |module: &IDxcBlob| -> Option<Vec<u8>> {
            let result = assembler.AssembleToContainer(module).ok()?;
            result.GetStatus().ok()?.ok().ok()?;
            let blob = result.GetResult().ok()?;
            Some(std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()).to_vec())
        };
        let mut bytes = assemble(&module?)?;
        if check {
            let canonical = assemble(&input.cast::<IDxcBlob>().ok()?)?;
            same_render_interface(original, &canonical, &bytes)?;
        }
        Validator::load(Some(&validator_path))
            .ok()?
            .validate(&mut bytes)
            .ok()?;
        Some(bytes)
    }
}
