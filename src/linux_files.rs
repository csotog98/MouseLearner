//! Escritura de archivos como si fuera el usuario real.
//!
//! En sistemas con escritorio es común lanzar herramientas elevadas (`sudo`) en una
//! sesión Wayland. Ese proceso pertenece a root y sus archivos quedarían con dueño
//! root; además en Wayland `$HOME` puede no estar exportado. Este módulo resuelve el
//! usuario y la ruta de destino reales a partir de las variables de entorno.

use std::fs;
use std::os::linux::fs::MetadataExt;
use std::path::{Path, PathBuf};

const SUDO_UID: &str = "SUDO_UID";
const SUDO_GID: &str = "SUDO_GID";
const SUDO_USER: &str = "SUDO_USER";

/// `true` si el proceso se ejecuta como root pero fue lanzado por otro usuario vía sudo.
fn invoked_by_other_user() -> bool {
    effective_uid() == 0 && std::env::var_os(SUDO_UID).is_some()
}

fn effective_uid() -> u32 {
    // SAFETY: `geteuid` no tiene requisitos y no puede fallar.
    unsafe { libc::geteuid() }
}

/// Carpeta de salida: `output` dentro del directorio base, creada si falta.
/// Ruta para `session_events.json`: carpeta de sesión numerada
/// (`output/<n>`) del directorio real del usuario si el directorio actual no
/// es suyo, o de este en otro caso.
pub fn output_path() -> PathBuf {
    let file_name = "session_events.json";
    let current = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    if !invoked_by_other_user() {
        return crate::recorder::allocate_session_dir(&current).join(file_name);
    }

    let target = sudo_home().unwrap_or_else(|| PathBuf::from("/tmp"));
    let dir_owned_by_target = fs::metadata(&current)
        .map(|metadata| Some(metadata.st_uid()) == sudo_uid())
        .unwrap_or(false);
    let base = if dir_owned_by_target {
        current
    } else {
        target
    };
    crate::recorder::allocate_session_dir(&base).join(file_name)
}

fn sudo_uid() -> Option<u32> {
    std::env::var(SUDO_UID).ok()?.parse().ok()
}

fn sudo_gid() -> Option<u32> {
    std::env::var(SUDO_GID).ok()?.parse().ok()
}

fn sudo_home() -> Option<PathBuf> {
    let user = std::env::var(SUDO_USER).ok()?;
    let name = std::ffi::CString::new(user).ok()?;
    // SAFETY: `getpwnam` devuelve un puntero a un `passwd` estático o nulo; solo se lee
    // `pw_dir` y se copia a un `PathBuf` antes de volver a llamar a funciones de libc.
    let entry = unsafe { libc::getpwnam(name.as_ptr()) };
    if entry.is_null() {
        return None;
    }
    // SAFETY: el puntero es no nulo y válido hasta la siguiente llamada a getpwnam.
    let dir = unsafe { (*entry).pw_dir };
    if dir.is_null() {
        return None;
    }
    // SAFETY: `pw_dir` es una cadena C terminada en nulo.
    let home = unsafe { std::ffi::CStr::from_ptr(dir) };
    Some(PathBuf::from(home.to_string_lossy().into_owned()))
}

/// Escribe el archivo y, si se ejecuta bajo sudo, lo deja en propiedad del usuario real.
pub fn write_owned_by_user(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    fs::write(path, contents)?;
    if invoked_by_other_user()
        && let (Some(uid), Some(gid)) = (sudo_uid(), sudo_gid())
    {
        let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        // SAFETY: la ruta es una cadena C válida y los uid/gid proceden de sudo.
        let result = unsafe { libc::chown(c_path.as_ptr(), uid, gid) };
        if result != 0 {
            let error = std::io::Error::last_os_error();
            eprintln!(
                "Aviso: no se pudo cambiar el propietario de {}: {error}",
                path.display()
            );
        }
    }
    Ok(())
}
