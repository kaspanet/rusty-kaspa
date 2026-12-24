use std::{
    env,
    ffi::{CStr, CString, c_char, c_int, c_void},
    fs,
    hint::black_box,
    ptr::{NonNull, null, null_mut},
    sync::OnceLock,
};

use criterion::{BenchmarkGroup, BenchmarkId, measurement::WallTime};
use libloading::{Library, Symbol};

static BORINGSSL: OnceLock<Option<Library>> = OnceLock::new();
static OPENSSL: OnceLock<Option<Library>> = OnceLock::new();

fn load_library(variable: &str) -> Option<Library> {
    let path = env::var_os(variable)?;
    let path = fs::canonicalize(&path).unwrap_or_else(|err| panic!("{variable}={path:?}: {err}"));
    // SAFETY: The benchmark operator explicitly supplies the shared library.
    Some(unsafe { Library::new(&path) }.unwrap_or_else(|err| panic!("{variable}={}: {err}", path.display())))
}

pub(super) fn bench_verify(group: &mut BenchmarkGroup<'_, WallTime>, name: &str, pubkey: &[u8], message: &[u8], signature: &[u8]) {
    if let Some(library) = BORINGSSL.get_or_init(|| load_library("SLH_DSA_BORINGSSL_LIBCRYPTO")) {
        bench_boringssl(group, library, name, pubkey, message, signature);
    }
    if let Some(library) = OPENSSL.get_or_init(|| load_library("SLH_DSA_OPENSSL_LIBCRYPTO")) {
        bench_openssl(group, library, name, pubkey, message, signature);
    }
}

fn bench_boringssl(
    group: &mut BenchmarkGroup<'_, WallTime>,
    library: &Library,
    name: &str,
    pubkey: &[u8],
    message: &[u8],
    signature: &[u8],
) {
    type Verify = unsafe extern "C" fn(*const u8, usize, *const u8, *const u8, usize, *const u8, usize) -> c_int;
    let (symbol, pubkey_len) = match name {
        "SLH-DSA-SHA2-128s" => (c"SLHDSA_SHA2_128S_verify", 32),
        "SLH-DSA-SHAKE-256f" => (c"SLHDSA_SHAKE_256F_verify", 64),
        _ => return,
    };
    assert_eq!(pubkey.len(), pubkey_len);
    // SAFETY: Both symbols have this signature in BoringSSL's openssl/slhdsa.h.
    let verify = unsafe { load_symbol::<Verify>(library, symbol) };
    let verify_signature = |message: &[u8], signature: &[u8]| {
        // SAFETY: All buffers are live for the call. The public key has the required
        // fixed length, and a null context with zero length is valid.
        let result =
            unsafe { verify(signature.as_ptr(), signature.len(), pubkey.as_ptr(), message.as_ptr(), message.len(), null(), 0) };
        result == 1
    };

    assert!(verify_signature(message, signature), "BoringSSL verification failed for {name}");
    group.bench_function(BenchmarkId::new(name, "boringssl"), |b| {
        b.iter(|| verify_signature(black_box(message), black_box(signature)));
    });
}

fn bench_openssl(
    group: &mut BenchmarkGroup<'_, WallTime>,
    library: &Library,
    name: &str,
    pubkey: &[u8],
    message: &[u8],
    signature: &[u8],
) {
    type NewRawPublicKey = unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, *const u8, usize) -> *mut c_void;
    type NewContext = unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_char) -> *mut c_void;
    type Fetch = unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> *mut c_void;
    type VerifyInit = unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void) -> c_int;
    type Verify = unsafe extern "C" fn(*mut c_void, *const u8, usize, *const u8, usize) -> c_int;

    let name_c = CString::new(name).unwrap();
    // SAFETY: These types match the respective declarations in OpenSSL's openssl/evp.h.
    let (new_raw_public_key, new_context, fetch, verify_init, verify, free_key, free_context, free_algorithm) = unsafe {
        (
            load_symbol::<NewRawPublicKey>(library, c"EVP_PKEY_new_raw_public_key_ex"),
            load_symbol::<NewContext>(library, c"EVP_PKEY_CTX_new_from_pkey"),
            load_symbol::<Fetch>(library, c"EVP_SIGNATURE_fetch"),
            load_symbol::<VerifyInit>(library, c"EVP_PKEY_verify_message_init"),
            load_symbol::<Verify>(library, c"EVP_PKEY_verify"),
            load_symbol::<Free>(library, c"EVP_PKEY_free"),
            load_symbol::<Free>(library, c"EVP_PKEY_CTX_free"),
            load_symbol::<Free>(library, c"EVP_SIGNATURE_free"),
        )
    };

    // SAFETY: The name and key are valid for the call, with OpenSSL's default library context and properties.
    let key = OpenSslObject::new(
        unsafe { new_raw_public_key(null_mut(), name_c.as_ptr(), null(), pubkey.as_ptr(), pubkey.len()) },
        free_key,
        "import the public key",
        name,
    );
    // SAFETY: The key outlives the verification context, and the null arguments select defaults.
    let ctx = OpenSslObject::new(unsafe { new_context(null_mut(), key.as_ptr(), null()) }, free_context, "create the context", name);
    // SAFETY: The algorithm name is NUL-terminated, and the null arguments select defaults.
    let algorithm = OpenSslObject::new(
        unsafe { fetch(null_mut(), name_c.as_ptr(), null()) },
        free_algorithm,
        "fetch the signature algorithm",
        name,
    );
    let verify_signature = |message: &[u8], signature: &[u8]| {
        // SAFETY: The context and algorithm are live, and Criterion runs this closure sequentially.
        // Initialize each one-shot message verification with the default empty context string.
        assert_eq!(unsafe { verify_init(ctx.as_ptr(), algorithm.as_ptr(), null()) }, 1, "OpenSSL verify init failed for {name}");
        // SAFETY: The context is initialized and the byte buffers are valid for the provided lengths.
        let result = unsafe { verify(ctx.as_ptr(), signature.as_ptr(), signature.len(), message.as_ptr(), message.len()) };
        result == 1
    };

    assert!(verify_signature(message, signature), "OpenSSL verification failed for {name}");
    group.bench_function(BenchmarkId::new(name, "openssl"), |b| {
        b.iter(|| assert!(verify_signature(black_box(message), black_box(signature)), "OpenSSL verification failed for {name}"));
    });
}

unsafe fn load_symbol<'lib, T>(library: &'lib Library, name: &CStr) -> Symbol<'lib, T> {
    // SAFETY: The caller supplies the exact type of this symbol in the loaded library.
    unsafe { library.get(name.to_bytes_with_nul()) }.unwrap_or_else(|err| panic!("Could not load {name:?}: {err}"))
}

type Free = unsafe extern "C" fn(*mut c_void);

struct OpenSslObject<'lib> {
    ptr: NonNull<c_void>,
    free: Symbol<'lib, Free>,
}

impl<'lib> OpenSslObject<'lib> {
    fn new(ptr: *mut c_void, free: Symbol<'lib, Free>, operation: &str, name: &str) -> Self {
        let ptr = NonNull::new(ptr).unwrap_or_else(|| panic!("OpenSSL could not {operation} for {name}"));
        Self { ptr, free }
    }

    fn as_ptr(&self) -> *mut c_void {
        self.ptr.as_ptr()
    }
}

impl Drop for OpenSslObject<'_> {
    fn drop(&mut self) {
        // SAFETY: Each owned pointer is paired with its matching OpenSSL destructor.
        unsafe { (self.free)(self.as_ptr()) };
    }
}
