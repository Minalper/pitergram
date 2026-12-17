;; Build with `wat2wasm uppercase.wat -o uppercase.wasm`.
;; Enable the plugins feature and set PITERGRAM_COMPOSER_WASM to the absolute
;; .wasm path before launch. Select text, click fx, review before sending.
;; One 64 KiB page. UTF-8 input and result at byte 0; lengths in bytes (1..16384).
(module
  (memory (export "memory") 1 1)
  (func (export "transform") (param $len i32) (result i32)
    (local $i i32) (local $c i32)
    (loop $next
      (local.set $c (i32.load8_u (local.get $i)))
      (if (i32.lt_u (i32.sub (local.get $c) (i32.const 97)) (i32.const 26))
        (then (i32.store8 (local.get $i) (i32.sub (local.get $c) (i32.const 32)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $next (i32.lt_u (local.get $i) (local.get $len))))
    (local.get $len)))
