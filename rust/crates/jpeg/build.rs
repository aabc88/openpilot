use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

const LIBJPEG_VERSION: &str = "3.1.4.1";
const LIBJPEG_VERSION_NUMBER: &str = "3001004";
const LIBJPEG_BUILD: &str = "3.1.4.1";
const LIBJPEG_API_VERSION: &str = "62";
const LIBJPEG_PROJECT_NAME: &str = "libjpeg-turbo";
const LIBJPEG_COPYRIGHT_YEAR: &str = "1991-2026";

const JPEG_SOURCES: &[&str] = &[
    "src/jcapimin.c",
    "src/wrapper/jcapistd-8.c",
    "src/wrapper/jcapistd-12.c",
    "src/wrapper/jcapistd-16.c",
    "src/wrapper/jccoefct-8.c",
    "src/wrapper/jccoefct-12.c",
    "src/wrapper/jccolor-8.c",
    "src/wrapper/jccolor-12.c",
    "src/wrapper/jccolor-16.c",
    "src/wrapper/jcdctmgr-8.c",
    "src/wrapper/jcdctmgr-12.c",
    "src/wrapper/jcdiffct-8.c",
    "src/wrapper/jcdiffct-12.c",
    "src/wrapper/jcdiffct-16.c",
    "src/jchuff.c",
    "src/jcicc.c",
    "src/jcinit.c",
    "src/jclhuff.c",
    "src/wrapper/jclossls-8.c",
    "src/wrapper/jclossls-12.c",
    "src/wrapper/jclossls-16.c",
    "src/wrapper/jcmainct-8.c",
    "src/wrapper/jcmainct-12.c",
    "src/wrapper/jcmainct-16.c",
    "src/jcmarker.c",
    "src/jcmaster.c",
    "src/jcomapi.c",
    "src/jcparam.c",
    "src/jcphuff.c",
    "src/wrapper/jcprepct-8.c",
    "src/wrapper/jcprepct-12.c",
    "src/wrapper/jcprepct-16.c",
    "src/wrapper/jcsample-8.c",
    "src/wrapper/jcsample-12.c",
    "src/wrapper/jcsample-16.c",
    "src/jctrans.c",
    "src/jdapimin.c",
    "src/wrapper/jdapistd-8.c",
    "src/wrapper/jdapistd-12.c",
    "src/wrapper/jdapistd-16.c",
    "src/jdatadst.c",
    "src/jdatasrc.c",
    "src/wrapper/jdcoefct-8.c",
    "src/wrapper/jdcoefct-12.c",
    "src/wrapper/jdcolor-8.c",
    "src/wrapper/jdcolor-12.c",
    "src/wrapper/jdcolor-16.c",
    "src/wrapper/jddctmgr-8.c",
    "src/wrapper/jddctmgr-12.c",
    "src/wrapper/jddiffct-8.c",
    "src/wrapper/jddiffct-12.c",
    "src/wrapper/jddiffct-16.c",
    "src/jdhuff.c",
    "src/jdicc.c",
    "src/jdinput.c",
    "src/jdlhuff.c",
    "src/wrapper/jdlossls-8.c",
    "src/wrapper/jdlossls-12.c",
    "src/wrapper/jdlossls-16.c",
    "src/wrapper/jdmainct-8.c",
    "src/wrapper/jdmainct-12.c",
    "src/wrapper/jdmainct-16.c",
    "src/jdmarker.c",
    "src/jdmaster.c",
    "src/wrapper/jdmerge-8.c",
    "src/wrapper/jdmerge-12.c",
    "src/jdphuff.c",
    "src/wrapper/jdpostct-8.c",
    "src/wrapper/jdpostct-12.c",
    "src/wrapper/jdpostct-16.c",
    "src/wrapper/jdsample-8.c",
    "src/wrapper/jdsample-12.c",
    "src/wrapper/jdsample-16.c",
    "src/jdtrans.c",
    "src/jerror.c",
    "src/jfdctflt.c",
    "src/wrapper/jfdctfst-8.c",
    "src/wrapper/jfdctfst-12.c",
    "src/wrapper/jfdctint-8.c",
    "src/wrapper/jfdctint-12.c",
    "src/wrapper/jidctflt-8.c",
    "src/wrapper/jidctflt-12.c",
    "src/wrapper/jidctfst-8.c",
    "src/wrapper/jidctfst-12.c",
    "src/wrapper/jidctint-8.c",
    "src/wrapper/jidctint-12.c",
    "src/wrapper/jidctred-8.c",
    "src/wrapper/jidctred-12.c",
    "src/jmemmgr.c",
    "src/jmemnobs.c",
    "src/jpeg_nbits.c",
    "src/wrapper/jquant1-8.c",
    "src/wrapper/jquant1-12.c",
    "src/wrapper/jquant2-8.c",
    "src/wrapper/jquant2-12.c",
    "src/wrapper/jutils-8.c",
    "src/wrapper/jutils-12.c",
    "src/wrapper/jutils-16.c",
    "src/jaricom.c",
    "src/jcarith.c",
    "src/jdarith.c",
];

fn pointer_bytes() -> usize {
    match env::var("CARGO_CFG_TARGET_POINTER_WIDTH")
        .expect("target pointer width")
        .as_str()
    {
        "64" => 8,
        "32" => 4,
        "16" => 2,
        other => panic!("unsupported target pointer width: {other}"),
    }
}

fn is_template_key(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn lookup<'a>(table: &[(&str, &'a str)], key: &str) -> &'a str {
    table
        .iter()
        .find_map(|&(name, value)| (name == key).then_some(value))
        .unwrap_or_else(|| panic!("unhandled JPEG template variable @{key}@"))
}

fn lookup_flag(flags: &[(&str, bool)], key: &str) -> bool {
    flags
        .iter()
        .find_map(|&(name, value)| (name == key).then_some(value))
        .unwrap_or_else(|| panic!("unhandled JPEG template flag {key}"))
}

fn substitute_vars(input: &str, vars: &[(&str, &str)]) -> String {
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('@') {
        output.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('@') {
            let key = &after[..end];
            if is_template_key(key) {
                output.push_str(lookup(vars, key));
                rest = &after[end + 1..];
                continue;
            }
        }
        output.push('@');
        rest = after;
    }
    output.push_str(rest);
    output
}

fn render_template(template: &str, vars: &[(&str, &str)], flags: &[(&str, bool)]) -> String {
    let mut output = String::with_capacity(template.len());
    for line in template.lines() {
        let trimmed = line.trim_start();
        let indent = &line[..line.len() - trimmed.len()];
        if let Some(rest) = trimmed
            .strip_prefix("#cmakedefine01")
            .and_then(|tail| tail.strip_prefix(char::is_whitespace))
        {
            let rest = rest.trim_start();
            let split = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let name = &rest[..split];
            assert!(!name.is_empty(), "empty #cmakedefine01 directive");
            let value = u8::from(lookup_flag(flags, name));
            let _ = writeln!(output, "{indent}#define {name} {value}");
        } else if let Some(rest) = trimmed
            .strip_prefix("#cmakedefine")
            .and_then(|tail| tail.strip_prefix(char::is_whitespace))
        {
            let rest = rest.trim_start();
            let split = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let (name, tail) = rest.split_at(split);
            assert!(!name.is_empty(), "empty #cmakedefine directive");
            if lookup_flag(flags, name) {
                let tail = substitute_vars(tail, vars);
                let _ = writeln!(output, "{indent}#define {name}{tail}");
            } else {
                let _ = writeln!(output, "{indent}/* #undef {name} */");
            }
        } else {
            output.push_str(&substitute_vars(line, vars));
            output.push('\n');
        }
    }
    assert!(
        !output.contains("#cmakedefine"),
        "unhandled #cmakedefine in JPEG header"
    );
    output
}

fn write_if_changed(path: &Path, contents: &str) {
    if fs::read_to_string(path).ok().as_deref() == Some(contents) {
        return;
    }
    fs::write(path, contents).expect("write configured JPEG header");
}

fn main() {
    if env::var_os("CARGO_FEATURE_NATIVE_SKIP_MIRI").is_none() {
        return;
    }

    let source = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"))
        .join("native/vendor");
    let source_src = source.join("src");
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("build output")).join("jpeg");
    fs::create_dir_all(&output).expect("create JPEG build output directory");

    let compiler = cc::Build::new().get_compiler();
    let target_os = env::var("CARGO_CFG_TARGET_OS").expect("target OS");
    let is_windows = target_os == "windows";
    let is_msvc = compiler.is_like_msvc();
    let is_gnu_or_clang = !is_msvc && (compiler.is_like_gnu() || compiler.is_like_clang());
    let size_t_bytes = pointer_bytes();
    let size_t = size_t_bytes.to_string();

    let hidden = if !is_windows && is_gnu_or_clang {
        r#"__attribute__((visibility("hidden")))"#
    } else {
        ""
    };
    let inline_attr = if is_msvc {
        "__forceinline"
    } else if is_gnu_or_clang {
        "__inline__ __attribute__((always_inline))"
    } else {
        "inline"
    };
    let thread_local = if is_msvc {
        "__declspec(thread)"
    } else if is_gnu_or_clang {
        "__thread"
    } else {
        ""
    };
    // Match CMakeLists.txt: __builtin_ctzl takes unsigned long, which only
    // matches size_t on LP64/ILP32 (not LLP64 64-bit Windows).
    let have_builtin_ctzl = is_gnu_or_clang && (!is_windows || size_t_bytes == 4);
    let have_intrin_h = is_msvc;

    let vars = [
        ("BUILD", LIBJPEG_BUILD),
        ("CMAKE_PROJECT_NAME", LIBJPEG_PROJECT_NAME),
        ("COPYRIGHT_YEAR", LIBJPEG_COPYRIGHT_YEAR),
        ("HIDDEN", hidden),
        ("INLINE", inline_attr),
        ("JPEG_LIB_VERSION", LIBJPEG_API_VERSION),
        ("LIBJPEG_TURBO_VERSION_NUMBER", LIBJPEG_VERSION_NUMBER),
        ("SIZE_T", size_t.as_str()),
        ("THREAD_LOCAL", thread_local),
        ("VERSION", LIBJPEG_VERSION),
    ];
    let flags = [
        ("C_ARITH_CODING_SUPPORTED", true),
        ("D_ARITH_CODING_SUPPORTED", true),
        ("HAVE_BUILTIN_CTZL", have_builtin_ctzl),
        ("HAVE_INTRIN_H", have_intrin_h),
        ("RIGHT_SHIFT_IS_UNSIGNED", false),
        ("WITH_SIMD", false),
    ];

    for (template_name, header_name) in [
        ("jconfig.h.in", "jconfig.h"),
        ("jconfigint.h.in", "jconfigint.h"),
        ("jversion.h.in", "jversion.h"),
    ] {
        let template_path = source_src.join(template_name);
        let template = fs::read_to_string(&template_path).expect("read JPEG header template");
        let rendered = render_template(&template, &vars, &flags);
        write_if_changed(&output.join(header_name), &rendered);
    }

    let mut jpeg = cc::Build::new();
    jpeg.out_dir(&output)
        .cargo_metadata(false)
        .opt_level(3)
        .pic(true)
        .warnings(false)
        .define("NDEBUG", None)
        .include(&output)
        .include(&source_src);
    if is_msvc {
        jpeg.define("_CRT_NONSTDC_NO_WARNINGS", None);
    }
    let vendor_relative = Path::new("native/vendor");
    for file in JPEG_SOURCES {
        jpeg.file(vendor_relative.join(file));
    }
    jpeg.compile("jpeg");

    cxx_build::bridge("src/bridge.rs")
        .file("native/bridge.cc")
        .file("native/turbo.cc")
        .include("native")
        .std("c++17")
        .compile("openpilot-jpeg-bridge");
    cc::Build::new()
        .file("native/encode.c")
        .include(&source_src)
        .include(&output)
        .std("c11")
        .compile("openpilot-jpeg-encode");

    println!("cargo:rustc-link-search=native={}", output.display());
    println!("cargo:rustc-link-lib=static=jpeg");
    if !is_windows {
        println!("cargo:rustc-link-lib=dl");
    }
    println!("cargo:source_include={}", source_src.display());
    println!("cargo:build_include={}", output.display());
    for path in [
        "src/bridge.rs",
        "native/bridge.h",
        "native/bridge.cc",
        "native/turbo.cc",
        "native/turbo.h",
        "native/encode.h",
        "native/encode.c",
        "native/vendor",
        "native/vendor/src/jconfig.h.in",
        "native/vendor/src/jconfigint.h.in",
        "native/vendor/src/jversion.h.in",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
}
