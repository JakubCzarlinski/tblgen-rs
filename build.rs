use std::{
    env,
    error::Error,
    ffi::OsStr,
    fs::read_dir,
    path::Path,
    process::{Command, exit},
    str,
};

const LLVM_MAJOR_VERSION: usize = if cfg!(feature = "llvm16-0") {
    16
} else if cfg!(feature = "llvm17-0") {
    17
} else if cfg!(feature = "llvm18-0") {
    18
} else if cfg!(feature = "llvm19-0") {
    19
} else if cfg!(feature = "llvm20-0") {
    20
} else if cfg!(feature = "llvm21-0") {
    21
} else if cfg!(feature = "llvm22-0") {
    22
} else {
    23
};

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    println!(
        "cargo:rerun-if-env-changed=TABLEGEN_{}0_PREFIX",
        LLVM_MAJOR_VERSION
    );
    let version = llvm_config(false, &["--version"])?;

    if !version.starts_with(&format!("{LLVM_MAJOR_VERSION}.")) {
        return Err(format!(
            "failed to find correct version ({LLVM_MAJOR_VERSION}.x.x) of llvm-config (found {version})",
        )
        .into());
    }

    println!("cargo:rerun-if-changed=wrapper.h");
    println!("cargo:rerun-if-changed=cc");
    let libdir = llvm_config(false, &["--libdir"])?;
    println!("cargo:rustc-link-search={libdir}");

    let includedir = llvm_config(false, &["--includedir"])?;
    build_c_library(Path::new(&includedir))?;
    let link_static = resolve_link_mode()?;

    // When using the shared libLLVM, it may not export all C++ symbols that
    // libCTableGen.a references (e.g. VarInit::getName()). Link the available
    // static component libs to cover the gap.
    if !link_static {
        for lib in &["LLVMTableGen", "LLVMSupport", "LLVMDemangle"] {
            if Path::new(&format!("{}/lib{}.a", libdir, lib)).exists() {
                println!("cargo:rustc-link-lib=static={}", lib);
            }
        }
    }

    for name in llvm_config(link_static, &["--libnames", "tablegen"])?
        .trim()
        .split(' ')
        .filter(|s| !s.is_empty())
    {
        let link_type = if name.ends_with(".a") {
            "static="
        } else if name.ends_with(".lib") {
            "" // rustc accepts MSVC static/import libs by bare name
        } else {
            "dylib="
        };
        println!(
            "cargo:rustc-link-lib={}{}",
            link_type,
            parse_library_name(name)?
        );
    }

    for flag in llvm_config(link_static, &["--system-libs", "tablegen"])?
        .trim()
        .split(' ')
        .filter(|s| !s.is_empty())
    {
        let flag = flag.trim_start_matches("-l");

        if flag.starts_with('/') {
            // llvm-config returns absolute paths for dynamically linked libraries.
            let path = Path::new(flag);

            println!(
                "cargo:rustc-link-search={}",
                path.parent().unwrap().display()
            );
            println!(
                "cargo:rustc-link-lib={}",
                parse_library_name(path.file_name().unwrap().to_str().unwrap())?
            );
        } else {
            let name = flag.strip_suffix(".lib").unwrap_or(flag);
            println!("cargo:rustc-link-lib={name}");
        }
    }

    println!("cargo:rerun-if-env-changed=CXXSTDLIB");
    let stdlib = match env::var("CXXSTDLIB") {
        Ok(name) if name.is_empty() => None,
        Ok(name) => Some(name),
        Err(env::VarError::NotPresent) => get_system_libcpp().map(str::to_owned),
        Err(error) => return Err(error.into()),
    };
    if let Some(name) = stdlib {
        let kind = if cfg!(feature = "static-cxx-stdlib") {
            let archive = Path::new(&libdir).join(format!("lib{name}.a"));
            if archive.is_file() {
                println!("cargo:rerun-if-changed={}", archive.display());
            }
            "static:-bundle="
        } else {
            ""
        };
        println!("cargo:rustc-link-lib={kind}{name}");
    }

    bindgen::builder()
        .header("wrapper.h")
        .clang_arg("-Icc/include")
        .clang_arg(format!("-I{includedir}"))
        .default_enum_style(bindgen::EnumVariation::ModuleConsts)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()?
        .write_to_file(Path::new(&env::var("OUT_DIR")?).join("bindings.rs"))?;

    Ok(())
}

fn build_c_library(includedir: &Path) -> Result<(), Box<dyn Error>> {
    let cxxflags = llvm_config(false, &["--cxxflags"])?;
    let unoptimized = env::var("OPT_LEVEL").as_deref() == Ok("0");
    let cxxflags = cxxflags.split_whitespace().filter(|flag| {
        !(flag.starts_with("-std:")
            || flag.starts_with("-std=")
            || unoptimized && flag.starts_with("-D_FORTIFY_SOURCE"))
    });

    cc::Build::new()
        .cpp(true)
        .cpp_link_stdlib(None)
        .flags(cxxflags)
        .files(
            read_dir("cc/lib")?
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .map(|entry| entry.path())
                .filter(|path| path.is_file() && path.extension() == Some(OsStr::new("cpp"))),
        )
        .include("cc/include")
        .include(includedir)
        .flag(if cfg!(target_env = "msvc") {
            "/WX-" // LLVM 22.1.7 headers trigger C4245/C4244 on MSVC; don't treat as errors
        } else {
            "-Werror"
        })
        .flag(if cfg!(target_env = "msvc") {
            "/W4"
        } else {
            "-Wall"
        })
        .flags(if cfg!(target_env = "msvc") {
            vec![] // /W4 already covers extras on MSVC
        } else {
            vec!["-Wno-unused-parameter"]
        })
        .std("c++20")
        .compile("CTableGen");

    Ok(())
}

fn get_system_libcpp() -> Option<&'static str> {
    if cfg!(target_env = "msvc") {
        None
    } else if cfg!(target_os = "macos") {
        Some("c++")
    } else {
        Some("stdc++")
    }
}

fn resolve_link_mode() -> Result<bool, Box<dyn Error>> {
    let available = llvm_config(true, &["--libnames", "tablegen"]).is_ok();
    if cfg!(feature = "force-static") {
        if !available {
            return Err(
                "LLVM static libraries not available but `force-static` feature is enabled".into(),
            );
        }
        Ok(true)
    } else {
        Ok(available)
    }
}

fn llvm_config(link_static: bool, arguments: &[&str]) -> Result<String, Box<dyn Error>> {
    let prefix = env::var_os(format!("TABLEGEN_{}0_PREFIX", LLVM_MAJOR_VERSION));
    let executable_name = if cfg!(target_os = "windows") {
        "llvm-config.exe"
    } else {
        "llvm-config"
    };
    let executable = prefix.as_ref().map_or_else(
        || Path::new(executable_name).to_path_buf(),
        |prefix| Path::new(prefix).join("bin").join(executable_name),
    );
    if prefix.is_some() {
        println!("cargo:rerun-if-changed={}", executable.display());
    }
    let mut command = Command::new(executable);
    if link_static {
        command.arg("--link-static");
    }
    command.args(arguments);
    let output = command
        .output()
        .map_err(|error| format!("failed to run {command:?}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "{command:?} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(str::from_utf8(&output.stdout)?.trim().into())
}

fn parse_library_name(name: &str) -> Result<&str, String> {
    if let Some(stem) = name.strip_prefix("lib") {
        return stem
            .split('.')
            .next()
            .ok_or_else(|| format!("failed to parse library name: {name}"));
    }
    if let Some(stem) = name.strip_suffix(".lib") {
        return Ok(stem);
    }
    Err(format!("failed to parse library name: {name}"))
}
