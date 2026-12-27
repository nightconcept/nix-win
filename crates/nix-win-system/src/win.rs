use anyhow::{Context, Result};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree, RPC_E_CHANGED_MODE};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenUser,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::PWSTR;

pub struct Handle(pub HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by this process and is closed only here.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Copies a string that Windows allocated with `LocalAlloc`, and frees it.
pub fn take_local(text: PWSTR) -> Result<String> {
    // SAFETY: the caller got `text` from a call that ends it with a NUL and gives it away.
    unsafe {
        let copied = text.to_string();
        LocalFree(Some(HLOCAL(text.0.cast())));
        Ok(copied?)
    }
}

pub fn own_token() -> Result<Handle> {
    let mut token = HANDLE::default();
    // SAFETY: `token` outlives the call.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
        .context("open the process token")?;
    Ok(Handle(token))
}

/// The SID of the account this process runs as, `S-1-5-21-...`.
pub fn own_sid() -> Result<String> {
    let token = own_token()?;
    let mut size = 0;
    // SAFETY: the first call only asks for the size.
    let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut size) };
    // A `TOKEN_USER` holds a pointer, so its buffer has to be aligned for one.
    let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
    let mut text = PWSTR::null();
    // SAFETY: `buffer` has room for `size` bytes and outlives the SID that points into it.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size,
            &mut size,
        )
        .context("read the process token")?;
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        ConvertSidToStringSidW(user.User.Sid, &mut text).context("write out the user's SID")?;
    }
    take_local(text)
}

/// COM on this thread, for as long as the value lives.
pub struct Com(bool);

impl Com {
    pub fn start() -> Result<Self> {
        // SAFETY: a call that succeeds is paired with the one in `drop`.
        let started = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        // The thread has COM already, with other threading, which does as well.
        if started == RPC_E_CHANGED_MODE {
            return Ok(Self(false));
        }
        started.ok().context("start COM")?;
        Ok(Self(true))
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: pairs with the call in `start`.
            unsafe { CoUninitialize() };
        }
    }
}

pub fn is_elevated() -> Result<bool> {
    let token = own_token()?;
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = size_of::<TOKEN_ELEVATION>() as u32;
    // SAFETY: `size` is that of `elevation`, and both outlive the call.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size,
            &mut size,
        )
    }
    .context("read the process token")?;
    Ok(elevation.TokenIsElevated != 0)
}
