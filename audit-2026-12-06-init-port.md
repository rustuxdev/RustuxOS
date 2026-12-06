# Scoped security audit — init port + handle registration helpers (2026-12-06)

**Profile:** quick (small diff; the trust-relevant surface is two fd→handle
registration helpers). **Scope:** `user/init` (new, near-verbatim upstream +
port preamble), `rt/src/handle.rs` (`register_fd_public`, `register_fd_as`,
`fd_of` made public), `rt/src/lib.rs` (net/tls modules restored), xtask
`--test-init` / init packing, `user/tshtest` kprobe additions. Out of scope:
kernel, upstream libs, previously audited modules.

## Hunter pass findings

1. **`register_fd_as(fd, obj_type)`** — registers an existing fd under an
   arbitrary object type. Misuse could mint a handle that *claims* to be a
   resource/console. **Assessed:** the port's object types are advisory
   (the kernel enforces no capability rights; power-off is the reboot
   syscall). The only caller is init, registering its own kernel-seeded
   std fds. Documented on the function. **No finding.**
2. **`fd_of` made public** — exposes raw fd resolution to programs. The
   handle table still owns lifetime; a program closing an fd behind a
   live Handle breaks its own table (same class as any fd API). **No
   finding.**
3. **init's port preamble** — registers fd 0/1 (kernel-seeded std
   streams) as CONSOLE and fd 1 as a RESOURCE stand-in. The resource
   stand-in is a documented fiction: the port's power-off needs no
   capability, and children only use the type for
   `take_startup_handle_of_type` lookups. **No finding.**
4. **init's wait loop** — verbatim upstream; bounded restarts, no
   unbounded loops, wait_many failure path repairs instead of spinning.
   **No finding.**
5. **tshtest kprobe** — test-only code, packed as /init only with
   `--test-init`. **No finding.**

## cve-now check

Classes: init/service-manager trust boundary, fd-table misuse. No
relevant published CVEs for the patterns used (the upstream init design
was already audited upstream; the port adds only fd registration).
Zero third-party dependencies.

**Verdict:** no confirmed findings outstanding.
