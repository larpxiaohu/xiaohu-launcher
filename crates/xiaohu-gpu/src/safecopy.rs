//! Reads of title memory in place, without a call into the system (x86_64
//! builds), where we know the pages are readable before touching them.
//!
//! A refresh reads title memory through the kernel
//! (`crate::host::copy_mapped`, `ReadProcessMemory` of our own process) so
//! that a page that is not there (the runtime remapping it, a streamed
//! texture's missing mips) makes the read fail instead of faulting. That is
//! a system call per range: 19,592 a frame in the refresh phase of one run,
//! 75.9 ms with their bytes, and under Wine each one also takes the lock
//! over the process's memory map.
//!
//! Here the bytes are copied by an unrolled SSE2 leaf routine up to 1 KiB
//! (falling back to `rep movsb` above 1 KiB to preserve ERMS/FSRM throughput
//! across alignments and L2-spilling sizes), only where the source is
//! known readable from our own notes, decided before the copy
//! (`crate::watch::read_only_why`): every 64 KiB block of the range is
//! view memory we made read-only ourselves and the runtime has not remapped
//! since, and the copy runs while the runtime cannot remap it
//! (`crate::watch::title_memory_reading_now`). Only into memory of ours
//! (`crate::host::read_to`). Anything else (write-watched heaps, whose
//! protection is the title's; blocks open for writing; memory that is no
//! title memory, such as the thread stack beside title memory that one run
//! read through its guard page) goes through the kernel, as before.
//!
//! Two kinds of memory are read in place with the guards not asked:
//! - a range that lies whole in one of the title's heaps committed at their
//!   reservation, the write-combined heap and the coherent heaps
//!   (`crate::regions::in_committed_heap`), with nothing asked at all: the
//!   title makes each with one call that reserves and commits it readable
//!   and writable, the runtime answers the call with plain committed memory
//!   and maps no view into it (`xiaohu_hle`, `XMemVirtualAlloc`), the
//!   title has no call that changes a protection, and it frees them only as
//!   it ends. Buffer objects' and taken buffers' bytes are read from them
//!   at every close of a lock;
//! - a range that views the runtime mapped show whole
//!   (`crate::titleviews::shown`), asked while the mapping holds still, for
//!   every reader ([`read`] says why such a view is readable).
//!
//! A vectored handler stays as a backstop: an access violation or in-page
//! error within the copy routine's load/store range sends the thread to the
//! failure return, and the kernel then reads the range. The reads above
//! expect none; one reader relies on it ([`copy_known`] of memory that
//! may be gone). Guard pages and stack overflows are not taken.

#[cfg(target_arch = "x86_64")]
std::arch::global_asm!(
    ".section .text,\"xr\"",
    ".p2align 4",
    ".globl xiaohu_read_in_place_small",
    ".def xiaohu_read_in_place_small; .scl 2; .type 32; .endef",
    ".seh_proc xiaohu_read_in_place_small",
    "xiaohu_read_in_place_small:",
    ".seh_endprologue",
    ".globl xiaohu_read_in_place_small_start",
    "xiaohu_read_in_place_small_start:",
    "cmp r8, 64",
    "jb 2f",
    "1:",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmm1, xmmword ptr [rdx + 16]",
    "movdqu xmm2, xmmword ptr [rdx + 32]",
    "movdqu xmm3, xmmword ptr [rdx + 48]",
    "movdqu xmmword ptr [rcx], xmm0",
    "movdqu xmmword ptr [rcx + 16], xmm1",
    "movdqu xmmword ptr [rcx + 32], xmm2",
    "movdqu xmmword ptr [rcx + 48], xmm3",
    "add rdx, 64",
    "add rcx, 64",
    "sub r8, 64",
    "cmp r8, 64",
    "jae 1b",
    "2:",
    "cmp r8, 16",
    "jb 4f",
    "3:",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmmword ptr [rcx], xmm0",
    "add rdx, 16",
    "add rcx, 16",
    "sub r8, 16",
    "cmp r8, 16",
    "jae 3b",
    "4:",
    "test r8, r8",
    "jz 8f",
    "test r8, 8",
    "jz 5f",
    "mov rax, qword ptr [rdx]",
    "mov qword ptr [rcx], rax",
    "add rdx, 8",
    "add rcx, 8",
    "5:",
    "test r8, 4",
    "jz 6f",
    "mov eax, dword ptr [rdx]",
    "mov dword ptr [rcx], eax",
    "add rdx, 4",
    "add rcx, 4",
    "6:",
    "test r8, 2",
    "jz 7f",
    "movzx eax, word ptr [rdx]",
    "mov word ptr [rcx], ax",
    "add rdx, 2",
    "add rcx, 2",
    "7:",
    "test r8, 1",
    "jz 8f",
    "mov al, byte ptr [rdx]",
    "mov byte ptr [rcx], al",
    "8:",
    ".globl xiaohu_read_in_place_small_end",
    "xiaohu_read_in_place_small_end:",
    "xor eax, eax",
    "ret",
    ".globl xiaohu_read_in_place_small_fault",
    "xiaohu_read_in_place_small_fault:",
    "mov eax, 1",
    "ret",
    ".seh_endproc",
    ".p2align 4",
    ".globl xiaohu_read_in_place",
    ".def xiaohu_read_in_place; .scl 2; .type 32; .endef",
    ".seh_proc xiaohu_read_in_place",
    "xiaohu_read_in_place:",
    "push rdi",
    ".seh_pushreg rdi",
    "push rsi",
    ".seh_pushreg rsi",
    ".seh_endprologue",
    "mov rdi, rcx",
    "mov rsi, rdx",
    "mov rcx, r8",
    ".globl xiaohu_read_in_place_at",
    "xiaohu_read_in_place_at:",
    "rep movsb",
    "xor eax, eax",
    "pop rsi",
    "pop rdi",
    "ret",
    ".globl xiaohu_read_in_place_fault",
    "xiaohu_read_in_place_fault:",
    "mov eax, 1",
    "pop rsi",
    "pop rdi",
    "ret",
    ".seh_endproc",

    // SSE2 fault-safe copy (dst=rcx, src=rdx, len=r8). Uses only Windows x64
    // volatile registers; every memory read/write lies in [sse2_begin, sse2_end).
    ".p2align 4",
    ".globl xiaohu_read_in_place_sse2",
    ".def xiaohu_read_in_place_sse2; .scl 2; .type 32; .endef",
    ".seh_proc xiaohu_read_in_place_sse2",
    "xiaohu_read_in_place_sse2:",
    ".seh_endprologue",
    ".globl xiaohu_read_in_place_sse2_begin",
    "xiaohu_read_in_place_sse2_begin:",
    "cmp r8, 16",
    "jb .Lsse_lt16",
    "cmp r8, 64",
    "ja .Lsse_gt64",
    "cmp r8, 32",
    "ja .Lsse_33_64",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmm1, xmmword ptr [rdx + r8 - 16]",
    "movdqu xmmword ptr [rcx], xmm0",
    "movdqu xmmword ptr [rcx + r8 - 16], xmm1",
    "xor eax, eax",
    "ret",
    ".Lsse_33_64:",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmm1, xmmword ptr [rdx + 16]",
    "movdqu xmm2, xmmword ptr [rdx + r8 - 32]",
    "movdqu xmm3, xmmword ptr [rdx + r8 - 16]",
    "movdqu xmmword ptr [rcx], xmm0",
    "movdqu xmmword ptr [rcx + 16], xmm1",
    "movdqu xmmword ptr [rcx + r8 - 32], xmm2",
    "movdqu xmmword ptr [rcx + r8 - 16], xmm3",
    "xor eax, eax",
    "ret",
    ".Lsse_lt16:",
    "cmp r8, 8",
    "jb .Lsse_lt8",
    "mov rax, qword ptr [rdx]",
    "mov r9, qword ptr [rdx + r8 - 8]",
    "mov qword ptr [rcx], rax",
    "mov qword ptr [rcx + r8 - 8], r9",
    "xor eax, eax",
    "ret",
    ".Lsse_lt8:",
    "cmp r8, 4",
    "jb .Lsse_lt4",
    "mov eax, dword ptr [rdx]",
    "mov r9d, dword ptr [rdx + r8 - 4]",
    "mov dword ptr [rcx], eax",
    "mov dword ptr [rcx + r8 - 4], r9d",
    "xor eax, eax",
    "ret",
    ".Lsse_lt4:",
    "test r8, r8",
    "jz .Lsse_done",
    "mov al, byte ptr [rdx]",
    "mov r9b, byte ptr [rdx + r8 - 1]",
    "mov r10, r8",
    "shr r10, 1",
    "mov r11b, byte ptr [rdx + r10]",
    "mov byte ptr [rcx], al",
    "mov byte ptr [rcx + r10], r11b",
    "mov byte ptr [rcx + r8 - 1], r9b",
    ".Lsse_done:",
    "xor eax, eax",
    "ret",
    ".Lsse_gt64:",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmmword ptr [rcx], xmm0",
    "mov r9, rcx",
    "and r9, 15",
    "mov r10, 16",
    "sub r10, r9",
    "add rcx, r10",
    "add rdx, r10",
    "sub r8, r10",
    "cmp r8, 64",
    "jb .Lsse_tail",
    ".p2align 4",
    ".Lsse_loop:",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmm1, xmmword ptr [rdx + 16]",
    "movdqu xmm2, xmmword ptr [rdx + 32]",
    "movdqu xmm3, xmmword ptr [rdx + 48]",
    "movdqa xmmword ptr [rcx], xmm0",
    "movdqa xmmword ptr [rcx + 16], xmm1",
    "movdqa xmmword ptr [rcx + 32], xmm2",
    "movdqa xmmword ptr [rcx + 48], xmm3",
    "add rdx, 64",
    "add rcx, 64",
    "sub r8, 64",
    "cmp r8, 64",
    "jae .Lsse_loop",
    ".Lsse_tail:",
    "test r8, r8",
    "jz .Lsse_done",
    "cmp r8, 32",
    "jb .Lsse_tail_lt32",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmm1, xmmword ptr [rdx + 16]",
    "movdqa xmmword ptr [rcx], xmm0",
    "movdqa xmmword ptr [rcx + 16], xmm1",
    "add rdx, 32",
    "add rcx, 32",
    "sub r8, 32",
    "jz .Lsse_done",
    ".Lsse_tail_lt32:",
    "cmp r8, 16",
    "jb .Lsse_tail_lt16",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqa xmmword ptr [rcx], xmm0",
    "add rdx, 16",
    "add rcx, 16",
    "sub r8, 16",
    "jz .Lsse_done",
    ".Lsse_tail_lt16:",
    "movdqu xmm0, xmmword ptr [rdx + r8 - 16]",
    "movdqu xmmword ptr [rcx + r8 - 16], xmm0",
    "xor eax, eax",
    "ret",
    ".globl xiaohu_read_in_place_sse2_end",
    "xiaohu_read_in_place_sse2_end:",
    ".globl xiaohu_read_in_place_sse2_fault",
    "xiaohu_read_in_place_sse2_fault:",
    "mov eax, 1",
    "ret",
    ".seh_endproc",

    // AVX2 fault-safe copy (dst=rcx, src=rdx, len=r8). Uses only Windows x64
    // volatile registers; every memory read/write lies in [avx2_begin, avx2_end).
    ".p2align 4",
    ".globl xiaohu_read_in_place_avx2",
    ".def xiaohu_read_in_place_avx2; .scl 2; .type 32; .endef",
    ".seh_proc xiaohu_read_in_place_avx2",
    "xiaohu_read_in_place_avx2:",
    ".seh_endprologue",
    ".globl xiaohu_read_in_place_avx2_begin",
    "xiaohu_read_in_place_avx2_begin:",
    "cmp r8, 32",
    "jb .Lavx_lt32",
    "cmp r8, 128",
    "ja .Lavx_gt128",
    "cmp r8, 64",
    "ja .Lavx_65_128",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymm1, ymmword ptr [rdx + r8 - 32]",
    "vmovdqu ymmword ptr [rcx], ymm0",
    "vmovdqu ymmword ptr [rcx + r8 - 32], ymm1",
    "vzeroupper",
    "xor eax, eax",
    "ret",
    ".Lavx_65_128:",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymm1, ymmword ptr [rdx + 32]",
    "vmovdqu ymm2, ymmword ptr [rdx + r8 - 64]",
    "vmovdqu ymm3, ymmword ptr [rdx + r8 - 32]",
    "vmovdqu ymmword ptr [rcx], ymm0",
    "vmovdqu ymmword ptr [rcx + 32], ymm1",
    "vmovdqu ymmword ptr [rcx + r8 - 64], ymm2",
    "vmovdqu ymmword ptr [rcx + r8 - 32], ymm3",
    "vzeroupper",
    "xor eax, eax",
    "ret",
    ".Lavx_lt32:",
    "cmp r8, 16",
    "jb .Lavx_lt16",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmm1, xmmword ptr [rdx + r8 - 16]",
    "movdqu xmmword ptr [rcx], xmm0",
    "movdqu xmmword ptr [rcx + r8 - 16], xmm1",
    "xor eax, eax",
    "ret",
    ".Lavx_lt16:",
    "cmp r8, 8",
    "jb .Lavx_lt8",
    "mov rax, qword ptr [rdx]",
    "mov r9, qword ptr [rdx + r8 - 8]",
    "mov qword ptr [rcx], rax",
    "mov qword ptr [rcx + r8 - 8], r9",
    "xor eax, eax",
    "ret",
    ".Lavx_lt8:",
    "cmp r8, 4",
    "jb .Lavx_lt4",
    "mov eax, dword ptr [rdx]",
    "mov r9d, dword ptr [rdx + r8 - 4]",
    "mov dword ptr [rcx], eax",
    "mov dword ptr [rcx + r8 - 4], r9d",
    "xor eax, eax",
    "ret",
    ".Lavx_lt4:",
    "test r8, r8",
    "jz .Lavx_done_no_ymm",
    "mov al, byte ptr [rdx]",
    "mov r9b, byte ptr [rdx + r8 - 1]",
    "mov r10, r8",
    "shr r10, 1",
    "mov r11b, byte ptr [rdx + r10]",
    "mov byte ptr [rcx], al",
    "mov byte ptr [rcx + r10], r11b",
    "mov byte ptr [rcx + r8 - 1], r9b",
    ".Lavx_done_no_ymm:",
    "xor eax, eax",
    "ret",
    ".Lavx_gt128:",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymmword ptr [rcx], ymm0",
    "mov r9, rcx",
    "and r9, 31",
    "mov r10, 32",
    "sub r10, r9",
    "add rcx, r10",
    "add rdx, r10",
    "sub r8, r10",
    "cmp r8, 128",
    "jb .Lavx_tail",
    ".p2align 4",
    ".Lavx_loop:",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymm1, ymmword ptr [rdx + 32]",
    "vmovdqu ymm2, ymmword ptr [rdx + 64]",
    "vmovdqu ymm3, ymmword ptr [rdx + 96]",
    "vmovdqa ymmword ptr [rcx], ymm0",
    "vmovdqa ymmword ptr [rcx + 32], ymm1",
    "vmovdqa ymmword ptr [rcx + 64], ymm2",
    "vmovdqa ymmword ptr [rcx + 96], ymm3",
    "add rdx, 128",
    "add rcx, 128",
    "sub r8, 128",
    "cmp r8, 128",
    "jae .Lavx_loop",
    ".Lavx_tail:",
    "test r8, r8",
    "jz .Lavx_done",
    "cmp r8, 64",
    "jb .Lavx_tail_lt64",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymm1, ymmword ptr [rdx + 32]",
    "vmovdqa ymmword ptr [rcx], ymm0",
    "vmovdqa ymmword ptr [rcx + 32], ymm1",
    "add rdx, 64",
    "add rcx, 64",
    "sub r8, 64",
    "jz .Lavx_done",
    ".Lavx_tail_lt64:",
    "cmp r8, 32",
    "jb .Lavx_tail_lt32",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqa ymmword ptr [rcx], ymm0",
    "add rdx, 32",
    "add rcx, 32",
    "sub r8, 32",
    "jz .Lavx_done",
    ".Lavx_tail_lt32:",
    "vmovdqu ymm0, ymmword ptr [rdx + r8 - 32]",
    "vmovdqu ymmword ptr [rcx + r8 - 32], ymm0",
    ".Lavx_done:",
    "vzeroupper",
    "xor eax, eax",
    "ret",
    ".globl xiaohu_read_in_place_avx2_end",
    "xiaohu_read_in_place_avx2_end:",
    ".globl xiaohu_read_in_place_avx2_fault",
    "xiaohu_read_in_place_avx2_fault:",
    "vzeroupper",
    "mov eax, 1",
    "ret",
    ".seh_endproc",

    // AVX-512 (F+VL) fault-safe copy (dst=rcx, src=rdx, len=r8). Uses only
    // Windows x64 volatile registers (EVEX zmm16..zmm19/ymm16..ymm17 need no
    // vzeroupper); aligns stores to 64-byte Write-Combining cache lines and
    // streams 256 bytes/iter. Every memory op lies in [avx512_begin, avx512_end).
    ".p2align 4",
    ".globl xiaohu_read_in_place_avx512",
    ".def xiaohu_read_in_place_avx512; .scl 2; .type 32; .endef",
    ".seh_proc xiaohu_read_in_place_avx512",
    "xiaohu_read_in_place_avx512:",
    ".seh_endprologue",
    ".globl xiaohu_read_in_place_avx512_begin",
    "xiaohu_read_in_place_avx512_begin:",
    "cmp r8, 64",
    "jb .Lavx512_lt64",
    "cmp r8, 256",
    "ja .Lavx512_gt256",
    "cmp r8, 128",
    "ja .Lavx512_129_256",
    "vmovdqu64 zmm16, zmmword ptr [rdx]",
    "vmovdqu64 zmm17, zmmword ptr [rdx + r8 - 64]",
    "vmovdqu64 zmmword ptr [rcx], zmm16",
    "vmovdqu64 zmmword ptr [rcx + r8 - 64], zmm17",
    "xor eax, eax",
    "ret",
    ".Lavx512_129_256:",
    "vmovdqu64 zmm16, zmmword ptr [rdx]",
    "vmovdqu64 zmm17, zmmword ptr [rdx + 64]",
    "vmovdqu64 zmm18, zmmword ptr [rdx + r8 - 128]",
    "vmovdqu64 zmm19, zmmword ptr [rdx + r8 - 64]",
    "vmovdqu64 zmmword ptr [rcx], zmm16",
    "vmovdqu64 zmmword ptr [rcx + 64], zmm17",
    "vmovdqu64 zmmword ptr [rcx + r8 - 128], zmm18",
    "vmovdqu64 zmmword ptr [rcx + r8 - 64], zmm19",
    "xor eax, eax",
    "ret",
    ".Lavx512_lt64:",
    "cmp r8, 32",
    "jb .Lavx512_lt32",
    "vmovdqu64 ymm16, ymmword ptr [rdx]",
    "vmovdqu64 ymm17, ymmword ptr [rdx + r8 - 32]",
    "vmovdqu64 ymmword ptr [rcx], ymm16",
    "vmovdqu64 ymmword ptr [rcx + r8 - 32], ymm17",
    "xor eax, eax",
    "ret",
    ".Lavx512_lt32:",
    "cmp r8, 16",
    "jb .Lavx512_lt16",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmm1, xmmword ptr [rdx + r8 - 16]",
    "movdqu xmmword ptr [rcx], xmm0",
    "movdqu xmmword ptr [rcx + r8 - 16], xmm1",
    "xor eax, eax",
    "ret",
    ".Lavx512_lt16:",
    "cmp r8, 8",
    "jb .Lavx512_lt8",
    "mov rax, qword ptr [rdx]",
    "mov r9, qword ptr [rdx + r8 - 8]",
    "mov qword ptr [rcx], rax",
    "mov qword ptr [rcx + r8 - 8], r9",
    "xor eax, eax",
    "ret",
    ".Lavx512_lt8:",
    "cmp r8, 4",
    "jb .Lavx512_lt4",
    "mov eax, dword ptr [rdx]",
    "mov r9d, dword ptr [rdx + r8 - 4]",
    "mov dword ptr [rcx], eax",
    "mov dword ptr [rcx + r8 - 4], r9d",
    "xor eax, eax",
    "ret",
    ".Lavx512_lt4:",
    "test r8, r8",
    "jz .Lavx512_done",
    "mov al, byte ptr [rdx]",
    "mov r9b, byte ptr [rdx + r8 - 1]",
    "mov r10, r8",
    "shr r10, 1",
    "mov r11b, byte ptr [rdx + r10]",
    "mov byte ptr [rcx], al",
    "mov byte ptr [rcx + r10], r11b",
    "mov byte ptr [rcx + r8 - 1], r9b",
    "xor eax, eax",
    "ret",
    ".Lavx512_gt256:",
    "vmovdqu64 zmm16, zmmword ptr [rdx]",
    "vmovdqu64 zmmword ptr [rcx], zmm16",
    "mov r9, rcx",
    "and r9, 63",
    "mov r10, 64",
    "sub r10, r9",
    "add rcx, r10",
    "add rdx, r10",
    "sub r8, r10",
    "cmp r8, 256",
    "jb .Lavx512_tail",
    ".p2align 4",
    ".Lavx512_loop:",
    "vmovdqu64 zmm16, zmmword ptr [rdx]",
    "vmovdqu64 zmm17, zmmword ptr [rdx + 64]",
    "vmovdqu64 zmm18, zmmword ptr [rdx + 128]",
    "vmovdqu64 zmm19, zmmword ptr [rdx + 192]",
    "vmovdqa64 zmmword ptr [rcx], zmm16",
    "vmovdqa64 zmmword ptr [rcx + 64], zmm17",
    "vmovdqa64 zmmword ptr [rcx + 128], zmm18",
    "vmovdqa64 zmmword ptr [rcx + 192], zmm19",
    "add rdx, 256",
    "add rcx, 256",
    "sub r8, 256",
    "cmp r8, 256",
    "jae .Lavx512_loop",
    ".Lavx512_tail:",
    "test r8, r8",
    "jz .Lavx512_done",
    "cmp r8, 128",
    "jb .Lavx512_tail_lt128",
    "vmovdqu64 zmm16, zmmword ptr [rdx]",
    "vmovdqu64 zmm17, zmmword ptr [rdx + 64]",
    "vmovdqa64 zmmword ptr [rcx], zmm16",
    "vmovdqa64 zmmword ptr [rcx + 64], zmm17",
    "add rdx, 128",
    "add rcx, 128",
    "sub r8, 128",
    "jz .Lavx512_done",
    ".Lavx512_tail_lt128:",
    "cmp r8, 64",
    "jb .Lavx512_tail_lt64",
    "vmovdqu64 zmm16, zmmword ptr [rdx]",
    "vmovdqa64 zmmword ptr [rcx], zmm16",
    "add rdx, 64",
    "add rcx, 64",
    "sub r8, 64",
    "jz .Lavx512_done",
    ".Lavx512_tail_lt64:",
    "vmovdqu64 zmm16, zmmword ptr [rdx + r8 - 64]",
    "vmovdqu64 zmmword ptr [rcx + r8 - 64], zmm16",
    ".Lavx512_done:",
    "xor eax, eax",
    "ret",
    ".globl xiaohu_read_in_place_avx512_end",
    "xiaohu_read_in_place_avx512_end:",
    ".globl xiaohu_read_in_place_avx512_fault",
    "xiaohu_read_in_place_avx512_fault:",
    "mov eax, 1",
    "ret",
    ".seh_endproc",
);

/// Up to 1 KiB, the SSE2 leaf routine avoids `rep movsb` startup and
/// callee-saved register push/pop overhead across alignments; above 1 KiB,
/// `rep movsb` preserves hardware ERMS/FSRM alignment and throughput.
#[cfg(target_arch = "x86_64")]
const SMALL_COPY_MAX: usize = 1024;

#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    /// Leaf SSE2 forward copy for `<= SMALL_COPY_MAX` bytes; 0 if done, 1 if
    /// a page faulted (part of `dst` may be written). `src` and `dst` must not
    /// overlap (forward copy, not `memmove`-safe).
    fn xiaohu_read_in_place_small(dst: *mut u8, src: *const u8, len: usize) -> u32;
    /// Copies `len` bytes from `src` to `dst` with `rep movsb`; 0 if done, 1
    /// if a page faulted (part of `dst` may be written). `src` and `dst` must
    /// not overlap (forward copy, not `memmove`-safe).
    fn xiaohu_read_in_place(dst: *mut u8, src: *const u8, len: usize) -> u32;
    /// Faulting-instruction ranges and their failure return addresses.
    static xiaohu_read_in_place_small_start: u8;
    static xiaohu_read_in_place_small_end: u8;
    static xiaohu_read_in_place_small_fault: u8;
    static xiaohu_read_in_place_at: u8;
    static xiaohu_read_in_place_fault: u8;

    fn xiaohu_read_in_place_sse2(dst: *mut u8, src: *const u8, len: usize) -> u32;
    static xiaohu_read_in_place_sse2_begin: u8;
    static xiaohu_read_in_place_sse2_end: u8;
    static xiaohu_read_in_place_sse2_fault: u8;

    fn xiaohu_read_in_place_avx2(dst: *mut u8, src: *const u8, len: usize) -> u32;
    static xiaohu_read_in_place_avx2_begin: u8;
    static xiaohu_read_in_place_avx2_end: u8;
    static xiaohu_read_in_place_avx2_fault: u8;

    fn xiaohu_read_in_place_avx512(dst: *mut u8, src: *const u8, len: usize) -> u32;
    static xiaohu_read_in_place_avx512_begin: u8;
    static xiaohu_read_in_place_avx512_end: u8;
    static xiaohu_read_in_place_avx512_fault: u8;
}

/// `XIAOHU_SAFECOPY_AVX512` (or `VICTORY_SAFECOPY_AVX512`): use
/// 64-byte WC-aligned AVX-512 fault-safe copy (when AVX-512 F+VL is supported
/// and `XIAOHU_SAFECOPY_SIMD` is not 0) plus single-atomic direct function
/// pointer dispatch that skips per-call `Once`/`OnceLock` checks.
/// Unset: ON, except on Intel CPUs before 12th gen (see
/// [`avx512_default_for`]); `1` forces it on, `0` forces it off.
#[cfg(target_arch = "x86_64")]
#[inline]
fn avx512_dispatch_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let val = std::env::var("XIAOHU_SAFECOPY_AVX512")
            .or_else(|_| std::env::var("VICTORY_SAFECOPY_AVX512"))
            .ok();
        match val.as_deref().map(str::trim) {
            Some("0" | "false" | "off" | "no" | "FALSE" | "OFF" | "NO") => false,
            Some("1" | "true" | "on" | "yes" | "TRUE" | "ON" | "YES") => true,
            _ => {
                let (vendor, family, model) = cpu_identity();
                avx512_default_for(&vendor, family, model)
            }
        }
    })
}

/// CPU vendor string (CPUID leaf 0) and display family / model (leaf 1).
#[cfg(target_arch = "x86_64")]
fn cpu_identity() -> ([u8; 12], u32, u32) {
    use std::arch::x86_64::__cpuid;
    let l0 = __cpuid(0);
    let mut vendor = [0u8; 12];
    vendor[0..4].copy_from_slice(&l0.ebx.to_le_bytes());
    vendor[4..8].copy_from_slice(&l0.edx.to_le_bytes());
    vendor[8..12].copy_from_slice(&l0.ecx.to_le_bytes());
    if l0.eax < 1 {
        return (vendor, 0, 0);
    }
    let (family, model) = display_family_model(__cpuid(1).eax);
    (vendor, family, model)
}

/// Display family and model from CPUID leaf 1 EAX (extended fields folded in
/// as both vendors document it).
const fn display_family_model(eax: u32) -> (u32, u32) {
    let base_family = (eax >> 8) & 0xF;
    let base_model = (eax >> 4) & 0xF;
    let ext_model = (eax >> 16) & 0xF;
    let ext_family = (eax >> 20) & 0xFF;
    let family = if base_family == 0xF { base_family + ext_family } else { base_family };
    let model = if base_family == 0x6 || base_family == 0xF { (ext_model << 4) | base_model } else { base_model };
    (family, model)
}

/// Whether the AVX-512 safe copy is on by default for this CPU (it is only
/// ever used when AVX-512 F+VL is also detected). Off on Intel CPUs before
/// 12th gen that have AVX-512 (Skylake-X / Cascade Lake-X, Cannon Lake,
/// Ice Lake, Tiger Lake, Rocket Lake), which can lower their clock under
/// 512-bit work; on for AMD (Zen 4 and later are the ones with AVX-512),
/// later Intel and every other CPU.
const fn avx512_default_for(vendor: &[u8; 12], family: u32, model: u32) -> bool {
    let intel = matches!(vendor, b"GenuineIntel");
    if !intel || family != 6 {
        return true;
    }
    !matches!(
        model,
        0x55 // Skylake-X / Cascade Lake-X (also Skylake-SP / Cascade Lake servers)
            | 0x66 // Cannon Lake
            | 0x7D | 0x7E // Ice Lake (client)
            | 0x8C | 0x8D // Tiger Lake
            | 0xA7 // Rocket Lake (11th gen desktop)
    )
}

/// `XIAOHU_SAFECOPY_SIMD` (or `VICTORY_SAFECOPY_SIMD`, default ON): use
/// aligned SSE2/AVX2/AVX-512 fault-safe copy routines instead of `rep movsb`
/// for in-place reads of title memory into upload/scratch buffers.
#[cfg(target_arch = "x86_64")]
fn simd_mode() -> u8 {
    // 0 = rep movsb, 1 = SSE2, 2 = AVX2, 3 = AVX-512 (F+VL)
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let val = std::env::var("XIAOHU_SAFECOPY_SIMD")
            .or_else(|_| std::env::var("VICTORY_SAFECOPY_SIMD"))
            .ok();
        let on = match val.as_deref().map(str::trim) {
            Some("0") => false,
            Some("1") => true,
            _ => true,
        };
        if !on {
            0
        } else if avx512_dispatch_on()
            && std::arch::is_x86_feature_detected!("avx512f")
            && std::arch::is_x86_feature_detected!("avx512vl")
        {
            3
        } else if std::arch::is_x86_feature_detected!("avx2") {
            2
        } else {
            // Microbench showed SSE2 trails `rep movsb` on >=4 KiB WB copies
            // (0.70-0.77x), while AVX2/AVX-512 beat `rep movsb` on WB/WC sizes.
            0
        }
    })
}

#[cfg(target_arch = "x86_64")]
type CopyFn = unsafe extern "C" fn(*mut u8, *const u8, usize) -> u32;

#[cfg(target_arch = "x86_64")]
static RESOLVED_COPY_FN: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(target_arch = "x86_64")]
#[cold]
#[inline(never)]
fn resolve_copy_fn() -> CopyFn {
    install();
    let f: CopyFn = match simd_mode() {
        3 => xiaohu_read_in_place_avx512,
        2 => xiaohu_read_in_place_avx2,
        1 => xiaohu_read_in_place_sse2,
        _ => xiaohu_read_in_place,
    };
    RESOLVED_COPY_FN.store(f as usize, std::sync::atomic::Ordering::Release);
    f
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn get_copy_fn() -> CopyFn {
    let p = RESOLVED_COPY_FN.load(std::sync::atomic::Ordering::Acquire);
    if p != 0 {
        // SAFETY: `resolve_copy_fn` only stores valid `CopyFn` addresses after `install()`.
        unsafe { std::mem::transmute::<usize, CopyFn>(p) }
    } else {
        resolve_copy_fn()
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn read_in_place_raw(dst: *mut u8, src: *const u8, len: usize) -> u32 {
    // SAFETY: caller guarantees `dst` is writable for `len` bytes.
    // `get_copy_fn()` ensures the VEH handler is installed before returning a copy function.
    unsafe { get_copy_fn()(dst, src, len) }
}

/// Copies `len` bytes forward from `src` to `dst` under the VEH backstop:
/// with `rep movsb`, or up to `SMALL_COPY_MAX` bytes with the SSE2 leaf
/// routine where `XIAOHU_SAFECOPY_SMALL` turns it on (default off: not yet
/// measured in the game).
///
/// # Safety
/// `dst` must be writable for `len` bytes, `[src, src + len)` and
/// `[dst, dst + len)` must not overlap (not `memmove`-safe), and [`install`]
/// must have registered the vectored handler.
#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn read_in_place(dst: *mut u8, src: *const u8, len: usize) -> bool {
    let small = crate::perf_flags::safecopy_small();
    // SAFETY: as this function's.
    if unsafe { read_in_place_with(small, dst, src, len) } {
        return true;
    }
    // The handler above ends the copy at any fault, also at one in title
    // memory that only waits for its first touch (`crate::ontouch`): made
    // again once that is committed.
    // SAFETY: as this function's.
    crate::ontouch::make_again(src as usize, len) && unsafe { read_in_place_with(small, dst, src, len) }
}

/// [`read_in_place`] with the SSE2 leaf routine for `<= SMALL_COPY_MAX`
/// bytes when `small`, else `rep movsb` at every size.
///
/// # Safety
/// As [`read_in_place`].
#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn read_in_place_with(small: bool, dst: *mut u8, src: *const u8, len: usize) -> bool {
    // SAFETY: caller guarantees `dst` is writable for `len` bytes, `src` and
    // `dst` do not overlap, and VEH is installed.
    unsafe {
        if small && len <= SMALL_COPY_MAX {
            xiaohu_read_in_place_small(dst, src, len) == 0
        } else {
            read_in_place_raw(dst, src, len) == 0
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, EXCEPTION_IN_PAGE_ERROR, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_fault(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched and the
        // faulting thread's context.
        unsafe {
            let r = &*(*info).ExceptionRecord;
            let code = r.ExceptionCode;
            if code != EXCEPTION_ACCESS_VIOLATION as NTSTATUS && code != EXCEPTION_IN_PAGE_ERROR as NTSTATUS {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            let context = &mut *(*info).ContextRecord;
            let rip = context.Rip as usize;
            let start = std::ptr::addr_of!(xiaohu_read_in_place_small_start) as usize;
            let end = std::ptr::addr_of!(xiaohu_read_in_place_small_end) as usize;
            if (start..end).contains(&rip) {
                // Not expected (the source is known readable, the destination
                // is ours): the kernel reads the range, as it would have.
                context.Rip = std::ptr::addr_of!(xiaohu_read_in_place_small_fault) as u64;
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            let avx512_begin = std::ptr::addr_of!(xiaohu_read_in_place_avx512_begin) as usize;
            let avx512_end = std::ptr::addr_of!(xiaohu_read_in_place_avx512_end) as usize;
            if rip >= avx512_begin && rip < avx512_end {
                context.Rip = std::ptr::addr_of!(xiaohu_read_in_place_avx512_fault) as u64;
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            if rip == std::ptr::addr_of!(xiaohu_read_in_place_at) as usize {
                // Not expected (the source is known readable, the destination
                // is ours): the kernel reads the range, as it would have.
                context.Rip = std::ptr::addr_of!(xiaohu_read_in_place_fault) as u64;
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            let avx_begin = std::ptr::addr_of!(xiaohu_read_in_place_avx2_begin) as usize;
            let avx_end = std::ptr::addr_of!(xiaohu_read_in_place_avx2_end) as usize;
            if rip >= avx_begin && rip < avx_end {
                context.Rip = std::ptr::addr_of!(xiaohu_read_in_place_avx2_fault) as u64;
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            let sse_begin = std::ptr::addr_of!(xiaohu_read_in_place_sse2_begin) as usize;
            let sse_end = std::ptr::addr_of!(xiaohu_read_in_place_sse2_end) as usize;
            if rip >= sse_begin && rip < sse_end {
                context.Rip = std::ptr::addr_of!(xiaohu_read_in_place_sse2_fault) as u64;
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            EXCEPTION_CONTINUE_SEARCH
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the handler reads the exception and moves only a thread that
    // faulted within our copy routines to that routine's failure return.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_fault));
    });
}

/// Returns `true` when `rip` lies inside the in-place copy routines whose
/// page faults are intentionally caught and redirected by [`on_fault`].
#[cfg(target_arch = "x86_64")]
pub(crate) fn is_fault_rip(rip: usize) -> bool {
    let start = std::ptr::addr_of!(xiaohu_read_in_place_small_start) as usize;
    let end = std::ptr::addr_of!(xiaohu_read_in_place_small_end) as usize;
    let sse_begin = std::ptr::addr_of!(xiaohu_read_in_place_sse2_begin) as usize;
    let sse_end = std::ptr::addr_of!(xiaohu_read_in_place_sse2_end) as usize;
    let avx_begin = std::ptr::addr_of!(xiaohu_read_in_place_avx2_begin) as usize;
    let avx_end = std::ptr::addr_of!(xiaohu_read_in_place_avx2_end) as usize;
    let avx512_begin = std::ptr::addr_of!(xiaohu_read_in_place_avx512_begin) as usize;
    let avx512_end = std::ptr::addr_of!(xiaohu_read_in_place_avx512_end) as usize;
    (start..end).contains(&rip)
        || rip == std::ptr::addr_of!(xiaohu_read_in_place_at) as usize
        || (sse_begin..sse_end).contains(&rip)
        || (avx_begin..avx_end).contains(&rip)
        || (avx512_begin..avx512_end).contains(&rip)
}

#[cfg(not(target_arch = "x86_64"))]
pub(crate) fn is_fault_rip(_rip: usize) -> bool {
    false
}

/// Since the last frame-rate line, reads of title memory that went through
/// the kernel, by why, as (reads, bytes): 0 into title memory (a title
/// buffer copy), 1 unused, 2 the runtime was changing the
/// range's mapping, 3 the guards' lock was held, 4 view memory the guards
/// know but do not hold read-only now, 5 memory the guards do not keep.
pub(crate) static NOT_IN_PLACE: [[std::sync::atomic::AtomicU64; 2]; 6] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 6];

/// Counts a read the kernel does, `why` as in [`NOT_IN_PLACE`].
pub(crate) fn not_in_place(why: usize, len: usize) {
    NOT_IN_PLACE[why][0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    NOT_IN_PLACE[why][1].fetch_add(len as u64, std::sync::atomic::Ordering::Relaxed);
}

/// How a copy or fill step's first read of title memory went
/// ([`step`]); the index of a row of [`STEPS`].
pub(crate) mod how {
    /// In place: views the runtime mapped show every byte ([`super::read`]).
    pub(crate) const VIEWS: u8 = 0;
    /// In place by the guards' rule (blocks read-only by our hand).
    pub(crate) const GUARDS: u8 = 1;
    /// Done on the card (`host::copy_late`, `host::fill_late`): no
    /// read on the CPU.
    #[cfg(feature = "diagnostics")]
    pub(crate) const CARD: u8 = 2;
    /// Through the kernel: the destination is title memory (a title buffer
    /// copy on the CPU), which is only written through it.
    pub(crate) const TITLE_DST: u8 = 3;
    /// Through the kernel: views do not show every byte and the guards'
    /// rule says no.
    pub(crate) const NOT_SHOWN: u8 = 4;
    /// Through the kernel: the runtime was changing the range's mapping.
    pub(crate) const CHANGING: u8 = 5;
    /// Through the kernel: the copy in place faulted (expected never).
    pub(crate) const FAULTED: u8 = 6;
    /// In place: the source lies whole in a heap of the title's committed
    /// at its reservation, for the run ([`super::read`]).
    pub(crate) const HEAPS: u8 = 7;
    /// No read of title memory (nothing to copy, or a diagnostics copy
    /// mode).
    pub(crate) const NONE: u8 = 8;
    #[cfg(feature = "diagnostics")]
    pub(crate) const N: usize = 9;
}

/// `XIAOHU_SAFECOPY_TRIM_TLS` (or `VICTORY_SAFECOPY_TRIM_TLS`, default ON in
/// plain release builds): skip dead `STEP` TLS reads/writes when `diagnostics`
/// is disabled (`Step::how()` only exists under `#[cfg(feature = "diagnostics")]`).
#[inline]
fn trim_step_tls() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        false
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| {
            let val = std::env::var("XIAOHU_SAFECOPY_TRIM_TLS")
                .or_else(|_| std::env::var("VICTORY_SAFECOPY_TRIM_TLS"))
                .ok();
            !matches!(val.as_deref().map(str::trim), Some("0" | "false" | "off" | "no" | "FALSE" | "OFF" | "NO"))
        })
    }
}

/// Outside a step.
const NOT_STEP: u8 = u8::MAX;

thread_local! {
    /// In a copy or fill step: [`how::NONE`] until its first read says how
    /// it went; [`NOT_STEP`] outside one.
    static STEP: std::cell::Cell<u8> = const { std::cell::Cell::new(NOT_STEP) };
}

/// While it lives, reads of title memory on this thread are a copy or
/// fill step's ([`step`]).
pub(crate) struct Step(());

impl Step {
    /// How the step's first read went ([`how`]).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn how(&self) -> u8 {
        STEP.with(|s| s.get())
    }
}

impl Drop for Step {
    #[inline]
    fn drop(&mut self) {
        if !trim_step_tls() {
            STEP.with(|s| s.set(NOT_STEP));
        }
    }
}

/// Reads of title memory on this thread are a copy or fill step's until
/// what it returns is dropped.
#[inline]
pub(crate) fn step() -> Step {
    if !trim_step_tls() {
        STEP.with(|s| s.set(how::NONE));
    }
    Step(())
}

/// Notes how a read went, if it is a step's first.
#[inline]
pub(crate) fn step_read(how: u8) {
    if !trim_step_tls() {
        STEP.with(|s| {
            if s.get() == how::NONE {
                s.set(how);
            }
        });
    }
}

/// Diagnostics: copy and fill steps since the last line, by producer
/// (`crate::host::StepFrom`) and [`how`] their first read went, as
/// (steps, bytes).
#[cfg(feature = "diagnostics")]
static STEPS: [[[std::sync::atomic::AtomicU64; 2]; how::N]; crate::host::StepFrom::N] =
    [const { [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; how::N] }; crate::host::StepFrom::N];

/// Diagnostics: counts a step of `from` of `len` bytes that went `how`.
#[cfg(feature = "diagnostics")]
pub(crate) fn count_step(from: crate::host::StepFrom, how: u8, len: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let row = &STEPS[from as usize][usize::from(how).min(how::N - 1)];
    row[0].fetch_add(1, Relaxed);
    row[1].fetch_add(len as u64, Relaxed);
}

/// Diagnostics: the steps' lines, one per producer that made steps, per
/// frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn steps_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    for from in crate::host::StepFrom::ALL {
        let r: Vec<[f64; 2]> = STEPS[from as usize]
            .iter()
            .map(|r| [r[0].swap(0, Relaxed) as f64 / frames, r[1].swap(0, Relaxed) as f64 / 1e6 / frames])
            .collect();
        let (steps, mb) = r.iter().fold((0.0, 0.0), |(n, b), r| (n + r[0], b + r[1]));
        if steps == 0.0 {
            continue;
        }
        let kernel: f64 = [how::TITLE_DST, how::NOT_SHOWN, how::CHANGING, how::FAULTED]
            .iter()
            .map(|&h| r[usize::from(h)][0])
            .sum();
        let f = |h: u8| {
            let r = r[usize::from(h)];
            format!("{:.0} ({:.2} MB)", r[0], r[1])
        };
        tracing::debug!(
            "  copy and fill steps per frame, {}: {steps:.0} steps, {mb:.2} MB; in place by the runtime's views {}, \
             by the guards' rule {}, in a heap committed at its reservation {}; on the card {}; through the kernel {kernel:.0}: the destination title memory {}, \
             views not showing every byte {}, the runtime changing the mapping {}, the copy in place faulted {}; \
             no read {}",
            from.name(),
            f(how::VIEWS),
            f(how::GUARDS),
            f(how::HEAPS),
            f(how::CARD),
            f(how::TITLE_DST),
            f(how::NOT_SHOWN),
            f(how::CHANGING),
            f(how::FAULTED),
            f(how::NONE),
        );
    }
}

/// Copies `len` bytes of title memory at `src` to `dst` with the in-place
/// copy routine and nothing asked first: for a source the caller knows
/// committed (the fed heap's memory, `crate::heapfeed`, shown whole by the
/// runtime's views when its card buffer was made, and reserved for the
/// run), or for one that may be gone, where a failed read is the answer
/// (a piece's system copy in the streaming allocator's arena, read by the
/// rectangle expansion at submission: `crate::draw`). False if a page
/// faulted (the vectored handler's backstop; part of `dst` may be
/// written): the caller then reads through the kernel or gives up. `dst`
/// is mapped writable memory of ours of `len` bytes that does not overlap
/// `[src, src + len)` (forward copy, not `memmove`-safe).
pub(crate) fn copy_known(src: *const u8, dst: *mut u8, len: usize) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: `dst` is the caller's mapped writable memory of `len`
        // bytes; a fault reading the source goes to the failure return.
        unsafe { read_in_place(dst, src, len) }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (src, dst, len);
        false
    }
}

/// [`copy_rows_once`], made again after a fault in title memory that waited
/// for its first touch (as [`read_in_place`]).
#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn copy_rows_raw(
    src: *const u8,
    dst: *mut u8,
    row_bytes: usize,
    src_pitch: usize,
    dst_pitch: usize,
    rows: usize,
) -> bool {
    // SAFETY: as this function's.
    let once = || unsafe { copy_rows_once(src, dst, row_bytes, src_pitch, dst_pitch, rows) };
    once() || {
        let span = src_pitch.saturating_mul(rows.saturating_sub(1)).saturating_add(row_bytes);
        crate::ontouch::make_again(src as usize, span) && once()
    }
}

/// Copies `rows` strided rows of `row_bytes` from `src` (stride `src_pitch`)
/// into `dst` (stride `dst_pitch`) with a single VEH install + SIMD dispatch
/// across the whole plane. Returns `false` if any row faults.
#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn copy_rows_once(
    src: *const u8,
    dst: *mut u8,
    row_bytes: usize,
    src_pitch: usize,
    dst_pitch: usize,
    rows: usize,
) -> bool {
    if rows == 0 || row_bytes == 0 {
        return true;
    }
    let copy_fn = get_copy_fn();
    if src_pitch == dst_pitch && src_pitch == row_bytes {
        // SAFETY: caller guarantees `dst` is writable for `rows * row_bytes`.
        return unsafe { copy_fn(dst, src, rows * row_bytes) == 0 };
    }
    for y in 0..rows {
        // SAFETY: caller guarantees each row lies inside `dst` and VEH catches any fault on `src`.
        let rc = unsafe { copy_fn(dst.add(y * dst_pitch), src.add(y * src_pitch), row_bytes) };
        if rc != 0 {
            return false;
        }
    }
    true
}

/// Fault-safe strided row copy for a source the caller knows is committed
/// (hoists VEH install and SIMD dispatch outside the row loop).
pub(crate) fn copy_known_rows(
    src: *const u8,
    dst: *mut u8,
    row_bytes: usize,
    src_pitch: usize,
    dst_pitch: usize,
    rows: usize,
) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: `dst` is mapped writable memory of ours for all `rows` rows.
        unsafe { copy_rows_raw(src, dst, row_bytes, src_pitch, dst_pitch, rows) }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (src, dst, row_bytes, src_pitch, dst_pitch, rows);
        false
    }
}

/// Fault-safe strided row copy with the same readability checks as [`read`]
/// performed once for `[src, src + total_src_len)`. Returns `false` if the
/// source is not known readable, is being remapped, or faults.
pub(crate) fn read_rows(
    src: *const u8,
    total_src_len: usize,
    dst: *mut u8,
    row_bytes: usize,
    src_pitch: usize,
    dst_pitch: usize,
    rows: usize,
) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::regions::in_committed_heap(src as usize, total_src_len) {
            let done = crate::vmcalls::timed(
                || unsafe { copy_rows_raw(src, dst, row_bytes, src_pitch, dst_pitch, rows) },
                |_| crate::vmcalls::Vm::ReadInPlace,
            );
            step_read(if done { how::HEAPS } else { how::FAULTED });
            return done;
        }
        let Some(_held) = crate::watch::title_memory_reading_now(src as usize, total_src_len) else {
            not_in_place(2, total_src_len);
            step_read(how::CHANGING);
            return false;
        };
        let shown = crate::titleviews::shown(src as usize, total_src_len);
        let taken = if shown {
            how::VIEWS
        } else {
            let why = crate::watch::read_only_why(src as usize, total_src_len);
            if why != 0 {
                not_in_place(2 + usize::from(why), total_src_len);
                step_read(how::NOT_SHOWN);
                return false;
            }
            how::GUARDS
        };
        let done = crate::vmcalls::timed(
            || unsafe { copy_rows_raw(src, dst, row_bytes, src_pitch, dst_pitch, rows) },
            |_| crate::vmcalls::Vm::ReadInPlace,
        );
        step_read(if done { taken } else { how::FAULTED });
        done
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (src, total_src_len, dst, row_bytes, src_pitch, dst_pitch, rows);
        false
    }
}

/// Copies `len` bytes of title memory at `src` to `dst` in place; false if
/// it did not (the source is not known readable, the runtime is changing
/// the range's mapping, or reads in place are off): the caller then reads
/// through the kernel. `dst` is mapped writable memory of ours of `len`
/// bytes that does not overlap `[src, src + len)` (forward copy, not
/// `memmove`-safe).
///
/// A source that views the runtime mapped show whole is read in place,
/// whoever reads it. The guards' rule
/// ([`crate::watch::read_only_why`]) knows readable only what they made
/// read-only themselves; memory nothing guards would go to the kernel. A
/// view the runtime mapped and told of (`crate::titleviews::title_memory_view`) is
/// committed (`xmem` commits a reserved section's pages before it tells;
/// under Wine the section is committed whole) and read-write, or read-only
/// by the guards' hand; it stays so until the runtime changes the mapping,
/// which it does only under [`crate::watch::title_memory_remapping`] and
/// after taking the view out of the table
/// ([`crate::watch::title_memory_remapped`]). The read holds
/// [`crate::watch::title_memory_reading_now`] across the question and the
/// copy, so a view found there stays mapped until the bytes are read.
///
/// What it assumes, as the guards do: the title changes view memory's
/// mapping and protection only through the runtime. If not, the copy
/// faults, the vectored handler sends it to the failure return, and the
/// kernel reads the range (counted as "the copy faulted").
pub(crate) fn read(src: *const u8, dst: *mut u8, len: usize) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        // A heap the title committed at its reservation: no view of the
        // runtime's, so nothing there is remapped or guarded and neither is
        // asked.
        if crate::regions::in_committed_heap(src as usize, len) {
            // SAFETY: `dst` is the caller's mapped writable memory of `len`
            // bytes; the source is committed readable memory of the
            // title's for the run (a fault goes to the failure return).
            let done = crate::vmcalls::timed(
                || unsafe { read_in_place(dst, src, len) },
                |_| crate::vmcalls::Vm::ReadInPlace,
            );
            step_read(if done { how::HEAPS } else { how::FAULTED });
            return done;
        }
        // While the runtime cannot change what the range shows; if it is
        // changing it now, the kernel reads it (and waits for it there).
        let Some(_held) = crate::watch::title_memory_reading_now(src as usize, len) else {
            not_in_place(2, len);
            step_read(how::CHANGING);
            return false;
        };
        // A source that views the runtime mapped show whole, asked while
        // the mapping holds still: a step's or any other reader's.
        let shown = crate::titleviews::shown(src as usize, len);
        let taken = if shown {
            how::VIEWS
        } else {
            // Known readable, asked while the mapping holds still.
            let why = crate::watch::read_only_why(src as usize, len);
            if why != 0 {
                not_in_place(2 + usize::from(why), len);
                step_read(how::NOT_SHOWN);
                return false;
            }
            how::GUARDS
        };
        // SAFETY: `dst` is the caller's mapped writable memory of `len`
        // bytes; the source's pages are committed and read-only by our
        // hand, or shown by views the runtime mapped committed, and stay
        // committed while `_held` is held.
        let done = crate::vmcalls::timed(
            || unsafe { read_in_place(dst, src, len) },
            |_| crate::vmcalls::Vm::ReadInPlace,
        );
        step_read(if done { taken } else { how::FAULTED });
        done
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (src, dst, len);
        false
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;

    #[test]
    fn avx512_default_off_on_intel_before_12th_gen_only() {
        const INTEL: &[u8; 12] = b"GenuineIntel";
        const AMD: &[u8; 12] = b"AuthenticAMD";
        // Leaf 1 EAX values of real parts -> (family, model).
        assert_eq!(display_family_model(0x000A_0671), (6, 0xA7)); // Rocket Lake i9-11900K
        assert_eq!(display_family_model(0x0007_06E5), (6, 0x7E)); // Ice Lake i7-1065G7
        assert_eq!(display_family_model(0x0008_06C1), (6, 0x8C)); // Tiger Lake i7-1165G7
        assert_eq!(display_family_model(0x0005_0657), (6, 0x55)); // Cascade Lake-X
        assert_eq!(display_family_model(0x0009_0672), (6, 0x97)); // Alder Lake i9-12900K
        assert_eq!(display_family_model(0x00A6_0F12), (0x19, 0x61)); // Zen 4 Ryzen 9 7950X
        assert_eq!(display_family_model(0x00B4_0F40), (0x1A, 0x44)); // Zen 5 Ryzen 9 9950X
        // Intel before 12th gen with AVX-512: off.
        for model in [0x55, 0x66, 0x7D, 0x7E, 0x8C, 0x8D, 0xA7] {
            assert!(!avx512_default_for(INTEL, 6, model), "intel model {model:#x}");
        }
        // Intel 12th gen and later, and Sapphire Rapids-class servers: on.
        for model in [0x97, 0x9A, 0xB7, 0xBA, 0xBF, 0xAA, 0xC6, 0x8F, 0xCF, 0xAD] {
            assert!(avx512_default_for(INTEL, 6, model), "intel model {model:#x}");
        }
        // AMD Zen 4 / Zen 5 and any other vendor: on.
        assert!(avx512_default_for(AMD, 0x19, 0x61));
        assert!(avx512_default_for(AMD, 0x1A, 0x44));
        assert!(avx512_default_for(b"HygonGenuine", 0x18, 0x00));
        assert!(avx512_default_for(b"CentaurHauls", 6, 0xA7));
        // Intel model numbers only mean these parts in family 6.
        assert!(avx512_default_for(INTEL, 0xF, 0xA7));
    }

    #[test]
    fn simd_copies_match_exact_bytes_across_lengths_and_alignments() {
        install();
        let src: Vec<u8> = (0..4096usize).map(|i| (i.wrapping_mul(131) ^ (i >> 3)) as u8).collect();
        let mut dst = vec![0u8; 4096 + 64];
        let mut fns: Vec<(&str, unsafe extern "C" fn(*mut u8, *const u8, usize) -> u32)> = vec![
            ("rep_movsb", xiaohu_read_in_place),
            ("sse2", xiaohu_read_in_place_sse2),
        ];
        if std::arch::is_x86_feature_detected!("avx2") {
            fns.push(("avx2", xiaohu_read_in_place_avx2));
        }
        if std::arch::is_x86_feature_detected!("avx512f") && std::arch::is_x86_feature_detected!("avx512vl") {
            fns.push(("avx512", xiaohu_read_in_place_avx512));
        }
        for (name, copy_fn) in fns {
            for len in (0..=260usize).chain([319, 320, 321, 511, 512, 513, 1024, 2048, 3071]) {
                for dst_align in [0usize, 1, 7, 15, 16, 17, 31, 32, 33, 63] {
                    for src_align in [0usize, 3, 15, 31, 63] {
                        let base = 16 + dst_align;
                        dst[base - 1] = 0xAA;
                        dst[base + len] = 0x55;
                        dst[base..base + len].fill(0xCC);
                        // SAFETY: src and dst slices are valid and disjoint.
                        let rc = unsafe { copy_fn(dst.as_mut_ptr().add(base), src.as_ptr().add(src_align), len) };
                        assert_eq!(rc, 0, "{name} len={len} dst_align={dst_align} src_align={src_align}");
                        assert_eq!(dst[base - 1], 0xAA, "{name} underwrite len={len}");
                        assert_eq!(dst[base + len], 0x55, "{name} overwrite len={len}");
                        assert_eq!(
                            &dst[base..base + len],
                            &src[src_align..src_align + len],
                            "{name} mismatch len={len} dst_align={dst_align} src_align={src_align}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn simd_copies_catch_page_faults_at_every_tail_size() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
            VirtualProtect,
        };
        install();
        // Reserve 2 pages: page 0 readable, page 1 PAGE_NOACCESS.
        // SAFETY: OS virtual memory allocation for test fault injection.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 8192, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as *mut u8;
        assert!(!base.is_null());
        let mut old = 0u32;
        // SAFETY: protecting the second page of our 8192-byte allocation.
        let ok = unsafe { VirtualProtect(base.add(4096).cast(), 4096, PAGE_NOACCESS, &mut old) };
        assert_ne!(ok, 0);

        let mut dst = vec![0u8; 4096];
        let mut fns: Vec<(&str, unsafe extern "C" fn(*mut u8, *const u8, usize) -> u32)> = vec![
            ("rep_movsb", xiaohu_read_in_place),
            ("sse2", xiaohu_read_in_place_sse2),
        ];
        if std::arch::is_x86_feature_detected!("avx2") {
            fns.push(("avx2", xiaohu_read_in_place_avx2));
        }
        if std::arch::is_x86_feature_detected!("avx512f") && std::arch::is_x86_feature_detected!("avx512vl") {
            fns.push(("avx512", xiaohu_read_in_place_avx512));
        }
        // Test faulting across the page boundary for all small, medium, and loop sizes.
        for (name, copy_fn) in fns {
            for len in [1usize, 2, 3, 4, 7, 8, 15, 16, 31, 32, 64, 92, 128, 129, 192, 256, 257, 320, 512, 1024] {
                for overlap in [1usize, len.min(16), len] {
                    let src = unsafe { base.add(4096 - (len - overlap)) };
                    let rc = unsafe { copy_fn(dst.as_mut_ptr(), src, len) };
                    assert_eq!(rc, 1, "{name} did not catch fault len={len} overlap={overlap}");
                }
            }
        }
        // SAFETY: freeing our test allocation.
        unsafe { VirtualFree(base.cast(), 0, MEM_RELEASE) };
    }

    #[test]
    fn bench_safecopy_simd_vs_rep_movsb() {
        use std::hint::black_box;
        use std::time::Instant;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, PAGE_WRITECOMBINE, VirtualAlloc, VirtualFree,
        };
        install();
        let src = vec![0x5Au8; 256 * 1024];
        let mut wb = vec![0u8; 256 * 1024 + 64];
        // SAFETY: OS virtual memory allocation with hardware Write-Combining attribute.
        let wc = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                256 * 1024 + 4096,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE | PAGE_WRITECOMBINE,
            )
        } as *mut u8;
        assert!(!wc.is_null());

        let cases: &[(&str, usize, usize)] = &[
            ("92B x 7500 (drawpackets/frame)", 92, 7500),
            ("256B x 2000", 256, 2000),
            ("4KiB x 500", 4096, 500),
            ("128KiB x 100 (transient/frame)", 128 * 1024, 100),
        ];
        let has_avx512 =
            std::arch::is_x86_feature_detected!("avx512f") && std::arch::is_x86_feature_detected!("avx512vl");
        for (mem_name, dst_ptr) in [("WB", wb.as_mut_ptr()), ("WC", wc)] {
            for &(label, len, count) in cases {
                let rounds = 40usize;
                let run = |f: unsafe extern "C" fn(*mut u8, *const u8, usize) -> u32| -> f64 {
                    // Warmup
                    for _ in 0..4 {
                        for k in 0..count {
                            let off = (k * 16) & 63;
                            unsafe { black_box(f(dst_ptr.add(off), src.as_ptr().add(off), len)) };
                        }
                    }
                    let t0 = Instant::now();
                    for _ in 0..rounds {
                        for k in 0..count {
                            let off = (k * 16) & 63;
                            unsafe { black_box(f(dst_ptr.add(off), src.as_ptr().add(off), len)) };
                        }
                    }
                    t0.elapsed().as_secs_f64() * 1000.0 / rounds as f64
                };
                let ms_rep = run(xiaohu_read_in_place);
                let ms_sse = run(xiaohu_read_in_place_sse2);
                let ms_avx = if std::arch::is_x86_feature_detected!("avx2") {
                    run(xiaohu_read_in_place_avx2)
                } else {
                    ms_sse
                };
                let ms_512 = if has_avx512 {
                    run(xiaohu_read_in_place_avx512)
                } else {
                    ms_avx
                };
                eprintln!(
                    "bench_safecopy [{mem_name}] {label}: rep_movsb={ms_rep:.4} ms ({:.1} ns/call), avx2={ms_avx:.4} ms ({:.1} ns/call, {:.2}x), avx512={ms_512:.4} ms ({:.1} ns/call, {:.2}x vs rep, {:.2}x vs avx2)",
                    ms_rep * 1e6 / count as f64,
                    ms_avx * 1e6 / count as f64,
                    ms_rep / ms_avx,
                    ms_512 * 1e6 / count as f64,
                    ms_rep / ms_512,
                    ms_avx / ms_512,
                );
            }
        }
        // SAFETY: freeing our test allocation.
        unsafe { VirtualFree(wc.cast(), 0, MEM_RELEASE) };
    }

    #[test]
    fn copy_known_rows_matches_row_by_row_and_catches_fault() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
            VirtualProtect,
        };
        install();
        // Tight & strided row layouts
        let (rows, row_bytes, src_pitch, dst_pitch) = (37usize, 317usize, 384usize, 512usize);
        let src: Vec<u8> = (0..rows * src_pitch).map(|i| ((i * 73) ^ (i >> 4)) as u8).collect();
        let mut dst = vec![0xAAu8; rows * dst_pitch];
        assert!(copy_known_rows(src.as_ptr(), dst.as_mut_ptr(), row_bytes, src_pitch, dst_pitch, rows));
        for y in 0..rows {
            assert_eq!(
                &dst[y * dst_pitch..y * dst_pitch + row_bytes],
                &src[y * src_pitch..y * src_pitch + row_bytes],
                "row {y} mismatch"
            );
            assert!(
                dst[y * dst_pitch + row_bytes..(y + 1) * dst_pitch].iter().all(|&b| b == 0xAA),
                "row {y} padding clobbered"
            );
        }
        // Tight equal-pitch fast path
        let mut tight = vec![0u8; rows * row_bytes];
        assert!(copy_known_rows(src.as_ptr(), tight.as_mut_ptr(), row_bytes, row_bytes, row_bytes, rows));
        assert_eq!(&tight[..], &src[..rows * row_bytes]);

        // Fault on second page
        // SAFETY: OS virtual memory allocation for test fault injection.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 8192, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as *mut u8;
        assert!(!base.is_null());
        let mut old = 0u32;
        // SAFETY: protecting second page of our 8192-byte allocation.
        assert_ne!(unsafe { VirtualProtect(base.add(4096).cast(), 4096, PAGE_NOACCESS, &mut old) }, 0);
        let mut out = vec![0u8; 8 * 512];
        // Starts 512 bytes before the unmapped page; row 2 hits PAGE_NOACCESS.
        // SAFETY: `base` has 4096 readable bytes followed by 4096 PAGE_NOACCESS bytes.
        let ok = unsafe { copy_known_rows(base.add(4096 - 512), out.as_mut_ptr(), 300, 384, 512, 4) };
        assert!(!ok, "copy_known_rows must return false on page fault");
        // SAFETY: freeing our test allocation.
        unsafe { VirtualFree(base.cast(), 0, MEM_RELEASE) };
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod small_copy_tests {
    use super::{
        SMALL_COPY_MAX, copy_known, install, read_in_place_with, xiaohu_read_in_place, xiaohu_read_in_place_small,
    };

    #[test]
    fn small_copy_matches_exact_bytes_across_lengths_and_alignments() {
        install();
        let mut src = vec![0u8; SMALL_COPY_MAX + 256];
        for (i, b) in src.iter_mut().enumerate() {
            *b = ((i * 73 + 19) & 0xff) as u8;
        }
        let mut dst = vec![0xA5u8; SMALL_COPY_MAX + 256];
        let lengths = [
            0, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33, 47, 48, 63, 64, 65, 95, 96, 127, 128, 129, 255, 256,
            512, 1023, SMALL_COPY_MAX, SMALL_COPY_MAX + 1, SMALL_COPY_MAX + 137,
        ];
        // Both routes: the SSE2 leaf routine (`XIAOHU_SAFECOPY_SMALL`) and
        // `rep movsb` (the default) must copy the same bytes.
        for small in [true, false] {
            for len in lengths {
                for src_off in [0usize, 1, 7, 15, 31] {
                    for dst_off in [0usize, 1, 3, 15, 31] {
                        dst.fill(0xA5);
                        // SAFETY: both ranges lie in their vectors, which do
                        // not overlap; VEH is installed above.
                        assert!(unsafe {
                            read_in_place_with(small, dst[dst_off..].as_mut_ptr(), src[src_off..].as_ptr(), len)
                        });
                        assert!(dst[..dst_off].iter().all(|&b| b == 0xA5));
                        assert_eq!(&dst[dst_off..dst_off + len], &src[src_off..src_off + len], "small={small}");
                        assert_eq!(dst[dst_off + len], 0xA5);
                    }
                }
            }
        }
        // And through the public entry, whichever route the switch picks.
        dst.fill(0xA5);
        assert!(copy_known(src.as_ptr(), dst.as_mut_ptr(), 100));
        assert_eq!(&dst[..100], &src[..100]);
    }

    #[test]
    fn small_and_large_copy_recover_cleanly_from_faults() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
            VirtualProtect,
        };
        let mut dst = vec![0u8; SMALL_COPY_MAX + 128];
        // Null source hits 64B/16B loops, 8/4/2/1 scalar tails, and >SMALL_COPY_MAX rep movsb.
        for len in [1, 2, 4, 8, 15, 16, 32, 64, 128, 256, SMALL_COPY_MAX, SMALL_COPY_MAX + 64] {
            assert!(!copy_known(std::ptr::null(), dst.as_mut_ptr(), len));
            for small in [true, false] {
                // SAFETY: VEH is installed by `copy_known` above; `dst` is writable for `len` bytes.
                assert!(!unsafe { read_in_place_with(small, dst.as_mut_ptr(), std::ptr::null(), len) });
            }
        }
        // Cross a readable page into a PAGE_NOACCESS page so the fault occurs mid-copy.
        // SAFETY: allocating two pages for this test and freeing them before return.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 8192, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        assert!(!base.is_null());
        let mut old = 0u32;
        // SAFETY: second page lies within the 8192-byte allocation.
        let ok = unsafe { VirtualProtect((base as *mut u8).add(4096).cast(), 4096, PAGE_NOACCESS, &mut old) };
        assert_ne!(ok, 0);
        for back in [1usize, 4, 8, 16, 32, 64, 100, 128, 200] {
            // SAFETY: `base + 4096 - back` starts inside the readable page and crosses into PAGE_NOACCESS.
            let src = unsafe { (base as *const u8).add(4096 - back) };
            let len = back + 32;
            assert!(!copy_known(src, dst.as_mut_ptr(), len));
            // SAFETY: VEH is installed by `copy_known` above; `dst` is writable for `len` bytes.
            assert_ne!(unsafe { xiaohu_read_in_place_small(dst.as_mut_ptr(), src, len) }, 0);
            // SAFETY: VEH is installed by `copy_known` above; `dst` is writable for `len` bytes.
            assert_ne!(unsafe { xiaohu_read_in_place(dst.as_mut_ptr(), src, len) }, 0);
        }
        // Verify >SMALL_COPY_MAX (`rep movsb`) mid-copy fault recovery through `copy_known`.
        // SAFETY: `base + 4096 - 64` crosses into PAGE_NOACCESS.
        let src_large = unsafe { (base as *const u8).add(4096 - 64) };
        assert!(!copy_known(src_large, dst.as_mut_ptr(), SMALL_COPY_MAX + 64));
        // SAFETY: matches the VirtualAlloc above.
        unsafe {
            VirtualFree(base, 0, MEM_RELEASE);
        }
    }

    #[test]
    #[ignore = "microbenchmark: run with --release -- --ignored --nocapture"]
    fn bench_safecopy_vs_rep_movsb() {
        use std::hint::black_box;
        use std::time::Instant;

        install();
        let max_len = 65_536usize;
        let src = vec![0x5Au8; max_len + 64];
        let mut dst = vec![0u8; max_len + 64];
        println!("off |      size |  rep movsb (ns / GB/s) | read_in_place (ns / GB/s) | speedup");
        for &off in &[0usize, 16] {
            for &len in &[16usize, 64, 128, 256, 512, 1024, 4096, 16_384, 65_536] {
                let iters = (64_000_000usize / len.max(64)).clamp(400, 1_000_000);
                let s = src[off..].as_ptr();
                let d = dst[off..].as_mut_ptr();

                for _ in 0..64 {
                    // SAFETY: `d` and `s` are valid for `len` bytes and VEH is installed.
                    unsafe { xiaohu_read_in_place(d, s, len) };
                }
                let t0 = Instant::now();
                for _ in 0..iters {
                    // SAFETY: exact baseline `rep movsb` routine.
                    let rc = unsafe { xiaohu_read_in_place(black_box(d), black_box(s), black_box(len)) };
                    black_box(rc);
                }
                let rep_ns = t0.elapsed().as_secs_f64() * 1e9 / iters as f64;

                let t1 = Instant::now();
                for _ in 0..iters {
                    // SAFETY: `d` and `s` are valid for `len` bytes and VEH is installed.
                    let ok = unsafe { read_in_place_with(true, black_box(d), black_box(s), black_box(len)) };
                    black_box(ok);
                }
                let disp_ns = t1.elapsed().as_secs_f64() * 1e9 / iters as f64;

                let gbps = |ns: f64| (len as f64) / ns;
                println!(
                    "{off:>3} | {len:>9} | {:>8.1} ns ({:>5.1} GB/s) | {:>11.1} ns ({:>5.1} GB/s) | {:>6.2}x",
                    rep_ns,
                    gbps(rep_ns),
                    disp_ns,
                    gbps(disp_ns),
                    rep_ns / disp_ns,
                );
            }
        }
    }
}
