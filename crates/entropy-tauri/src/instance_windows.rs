// SPDX-License-Identifier: AGPL-3.0-or-later
//! Per-user/session pipe namespace and explicit same-user access control.

use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle};

use interprocess::local_socket::{GenericNamespaced, ListenerOptions, Name, prelude::*};
use interprocess::os::windows::local_socket::ListenerOptionsExt;
use interprocess::os::windows::security_descriptor::SecurityDescriptor;
use widestring::U16CString;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetSecurityInfo, SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::PWSTR;

pub(super) struct Identity {
    sid: String,
    session: u32,
}

struct Token(HANDLE);
impl Drop for Token {
    fn drop(&mut self) {
        // SAFETY: this owns the token handle returned by OpenProcessToken.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
struct LocalMemory(*mut std::ffi::c_void);
impl Drop for LocalMemory {
    fn drop(&mut self) {
        // SAFETY: the Windows security APIs below allocate these blocks with LocalAlloc.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0)));
        }
    }
}
fn other(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

fn sid_string(sid: PSID) -> io::Result<String> {
    let mut text = PWSTR::null();
    // SAFETY: sid is supplied by a successful token/security-descriptor query and
    // its backing allocation remains alive until this conversion completes.
    unsafe { ConvertSidToStringSidW(sid, &mut text) }.map_err(other)?;
    let _allocation = LocalMemory(text.0.cast());
    // SAFETY: ConvertSidToStringSidW returns a NUL-terminated UTF-16 SID string.
    unsafe { text.to_string() }.map_err(other)
}

impl Identity {
    pub(super) fn current() -> io::Result<Self> {
        let mut token = HANDLE::default();
        // SAFETY: current-process pseudo-handle is valid; the out pointer lives here.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.map_err(other)?;
        let token = Token(token);
        // TOKEN_USER contains one SID (at most 68 bytes). The pointer-sized array
        // provides its required alignment and a fixed, generous bound.
        let mut buffer = [0_usize; 64];
        let mut length = 0;
        // SAFETY: the writable buffer is correctly aligned and its full byte size is passed.
        unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                Some(buffer.as_mut_ptr().cast()),
                std::mem::size_of_val(&buffer) as u32,
                &mut length,
            )
        }
        .map_err(other)?;
        if (length as usize) < std::mem::size_of::<TOKEN_USER>()
            || length as usize > std::mem::size_of_val(&buffer)
        {
            return Err(io::Error::other("invalid token-user size"));
        }
        // SAFETY: the successful query initialized a TOKEN_USER at the aligned buffer start.
        let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
        let sid = sid_string(user.User.Sid)?;
        let mut session = 0;
        // SAFETY: current process ID is valid; session is a writable out parameter.
        unsafe { ProcessIdToSessionId(std::process::id(), &mut session) }.map_err(other)?;
        Ok(Self { sid, session })
    }

    pub(super) fn name(&self) -> io::Result<Name<'static>> {
        format!("io.entropy.Entropy.Tauri.{}.{}", self.sid, self.session)
            .to_ns_name::<GenericNamespaced>()
            .map(Name::into_owned)
    }

    pub(super) fn listener_options(
        &self,
        name: Name<'static>,
    ) -> Result<ListenerOptions<'static>, String> {
        // Both owner and DACL name the current user explicitly. No Everyone or
        // anonymous access: the kernel authenticates clients before accept.
        let sddl = U16CString::from_str(format!("O:{}D:P(A;;GA;;;{})", self.sid, self.sid))
            .map_err(|error| error.to_string())?;
        let descriptor =
            SecurityDescriptor::deserialize(sddl.as_ucstr()).map_err(|error| error.to_string())?;
        Ok(ListenerOptions::new()
            .name(name)
            .security_descriptor(descriptor))
    }

    pub(super) fn check_client(&self, _stream: &LocalSocketStream) -> io::Result<()> {
        // The listener's explicit DACL enforces current-user-only client access.
        Ok(())
    }

    pub(super) fn check_server(&self, stream: &LocalSocketStream) -> io::Result<()> {
        let LocalSocketStream::NamedPipe(pipe) = stream;
        let handle = HANDLE(pipe.as_handle().as_raw_handle());
        let mut owner = PSID::default();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the pipe handle remains borrowed from stream; GetSecurityInfo
        // returns an owned LocalAlloc descriptor and an owner SID within it.
        unsafe {
            GetSecurityInfo(
                handle,
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                Some(&mut owner),
                None,
                None,
                None,
                Some(&mut descriptor),
            )
        }
        .ok()
        .map_err(other)?;
        let _allocation = LocalMemory(descriptor.0);
        if sid_string(owner)? == self.sid {
            Ok(())
        } else {
            Err(io::ErrorKind::PermissionDenied.into())
        }
    }
}
