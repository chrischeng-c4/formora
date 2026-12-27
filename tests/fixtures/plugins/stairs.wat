;; Clean-room Formora ABI v1 WASM plugin: `stairs.build`
;; Generates `steps` cube entities ascending along +Z (and stepping along +Y).
;; Units: metres, right-handed, Z up. Zero imports. Deterministic.
(module
  (memory (export "memory") 2 4096)

  ;; Heap starts after static data (0x2000).
  (global $heap (mut i32) (i32.const 8192))
  (global $out_ptr (mut i32) (i32.const 0))
  (global $out_len (mut i32) (i32.const 0))
  (global $found (mut i32) (i32.const 0))
  (global $obj_ptr (mut i32) (i32.const 0))
  (global $obj_len (mut i32) (i32.const 0))

  ;; Static JSON fragments and key names.
  (data (i32.const 1024) "\"input\"")            ;; ptr=1024 len=7
  (data (i32.const 1040) "\"steps\"")            ;; ptr=1040 len=7
  (data (i32.const 1056) "\"step_height\"")      ;; ptr=1056 len=13
  (data (i32.const 1080) "\"step_depth\"")       ;; ptr=1080 len=12
  (data (i32.const 1100) "\"width\"")            ;; ptr=1100 len=7
  (data (i32.const 1116) "\"seed\"")             ;; ptr=1116 len=6

  (data (i32.const 1200) "{\"operations\":[")    ;; ptr=1200 len=15
  (data (i32.const 1224) "{\"operation\":\"scene.create\",\"input\":{\"id\":\"step_") ;; ptr=1224 len=48
  (data (i32.const 1280) "\",\"kind\":\"cube\",\"size\":[") ;; ptr=1280 len=24
  (data (i32.const 1312) "],\"translation\":[0,") ;; ptr=1312 len=19
  (data (i32.const 1344) "]}}")                  ;; ptr=1344 len=3
  (data (i32.const 1360) "],\"result\":{\"seed\":") ;; ptr=1360 len=19
  (data (i32.const 1392) ",\"step_depth\":")     ;; ptr=1392 len=14
  (data (i32.const 1416) ",\"step_height\":")    ;; ptr=1416 len=15
  (data (i32.const 1440) ",\"steps\":")          ;; ptr=1440 len=9
  (data (i32.const 1460) ",\"total_height\":")   ;; ptr=1460 len=16
  (data (i32.const 1488) ",\"width\":")          ;; ptr=1488 len=9

  ;; Ensure linear memory covers at least `needed_end` bytes.
  (func $ensure_mem (param $needed_end i32)
    (local $cur_bytes i32)
    (local $missing i32)
    (local $pages i32)
    (local.set $cur_bytes (i32.mul (memory.size) (i32.const 65536)))
    (if (i32.gt_u (local.get $needed_end) (local.get $cur_bytes))
      (then
        (local.set $missing (i32.sub (local.get $needed_end) (local.get $cur_bytes)))
        (local.set $pages (i32.div_u (i32.add (local.get $missing) (i32.const 65535)) (i32.const 65536)))
        (if (i32.eq (memory.grow (local.get $pages)) (i32.const -1))
          (then (unreachable))
        )
      )
    )
  )

  ;; ABI v1: bump allocator returning 8-byte aligned pointer.
  (func (export "alloc") (param $size i32) (result i32)
    (local $ptr i32)
    (local $aligned i32)
    (local.set $ptr (i32.and (i32.add (global.get $heap) (i32.const 7)) (i32.const -8)))
    (local.set $aligned (i32.add (local.get $ptr) (local.get $size)))
    (call $ensure_mem (local.get $aligned))
    (global.set $heap (local.get $aligned))
    (local.get $ptr)
  )

  (func $push_byte (param $b i32)
    (local $pos i32)
    (local.set $pos (i32.add (global.get $out_ptr) (global.get $out_len)))
    (call $ensure_mem (i32.add (local.get $pos) (i32.const 1)))
    (i32.store8 (local.get $pos) (local.get $b))
    (global.set $out_len (i32.add (global.get $out_len) (i32.const 1)))
  )

  (func $push_str (param $src i32) (param $len i32)
    (local $i i32)
    (local.set $i (i32.const 0))
    (block $done
      (loop $loop
        (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
        (call $push_byte (i32.load8_u (i32.add (local.get $src) (local.get $i))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $loop)
      )
    )
  )

  ;; Writes unsigned 64-bit integer in base 10 using scratch buffer at 0x0100.
  (func $push_u64 (param $v i64)
    (local $len i32)
    (local $i i32)
    (if (i64.eqz (local.get $v))
      (then
        (call $push_byte (i32.const 48))
        (return)
      )
    )
    (local.set $len (i32.const 0))
    (block $done
      (loop $digits
        (br_if $done (i64.eqz (local.get $v)))
        (i32.store8
          (i32.add (i32.const 256) (local.get $len))
          (i32.add (i32.const 48) (i32.wrap_i64 (i64.rem_u (local.get $v) (i64.const 10))))
        )
        (local.set $v (i64.div_u (local.get $v) (i64.const 10)))
        (local.set $len (i32.add (local.get $len) (i32.const 1)))
        (br $digits)
      )
    )
    (local.set $i (local.get $len))
    (block $out_done
      (loop $out
        (br_if $out_done (i32.eqz (local.get $i)))
        (local.set $i (i32.sub (local.get $i) (i32.const 1)))
        (call $push_byte (i32.load8_u (i32.add (i32.const 256) (local.get $i))))
        (br $out)
      )
    )
  )

  ;; Writes a finite f64 with up to 9 decimal digits and trimmed trailing zeros.
  ;; Uses scratch buffer at 0x0200..0x0209.
  (func $push_f64 (param $x f64)
    (local $int_part i64)
    (local $frac i64)
    (local $rem f64)
    (local $i i32)
    (local $end i32)
    (if (f64.lt (local.get $x) (f64.const 0.0))
      (then
        (call $push_byte (i32.const 45))
        (local.set $x (f64.neg (local.get $x)))
      )
    )
    (local.set $int_part (i64.trunc_f64_u (local.get $x)))
    (local.set $rem (f64.sub (local.get $x) (f64.convert_i64_u (local.get $int_part))))
    (local.set $frac (i64.trunc_f64_u (f64.add (f64.mul (local.get $rem) (f64.const 1000000000.0)) (f64.const 0.5))))
    (if (i64.ge_u (local.get $frac) (i64.const 1000000000))
      (then
        (local.set $frac (i64.sub (local.get $frac) (i64.const 1000000000)))
        (local.set $int_part (i64.add (local.get $int_part) (i64.const 1)))
      )
    )
    (call $push_u64 (local.get $int_part))
    (if (i64.eqz (local.get $frac))
      (then (return))
    )
    (local.set $i (i32.const 9))
    (block $fill_done
      (loop $fill
        (br_if $fill_done (i32.eqz (local.get $i)))
        (local.set $i (i32.sub (local.get $i) (i32.const 1)))
        (i32.store8
          (i32.add (i32.const 512) (local.get $i))
          (i32.add (i32.const 48) (i32.wrap_i64 (i64.rem_u (local.get $frac) (i64.const 10))))
        )
        (local.set $frac (i64.div_u (local.get $frac) (i64.const 10)))
        (br $fill)
      )
    )
    (local.set $end (i32.const 9))
    (block $trim_done
      (loop $trim
        (br_if $trim_done (i32.eqz (local.get $end)))
        (br_if $trim_done (i32.ne (i32.load8_u (i32.add (i32.const 512) (i32.sub (local.get $end) (i32.const 1)))) (i32.const 48)))
        (local.set $end (i32.sub (local.get $end) (i32.const 1)))
        (br $trim)
      )
    )
    (if (i32.gt_u (local.get $end) (i32.const 0))
      (then
        (call $push_byte (i32.const 46))
        (call $push_str (i32.const 512) (local.get $end))
      )
    )
  )

  (func $is_ws (param $b i32) (result i32)
    (i32.or
      (i32.or (i32.eq (local.get $b) (i32.const 32)) (i32.eq (local.get $b) (i32.const 9)))
      (i32.or (i32.eq (local.get $b) (i32.const 10)) (i32.eq (local.get $b) (i32.const 13)))
    )
  )

  (func $skip_ws (param $pos i32) (param $end i32) (result i32)
    (block $done
      (loop $loop
        (br_if $done (i32.ge_u (local.get $pos) (local.get $end)))
        (br_if $done (i32.eqz (call $is_ws (i32.load8_u (local.get $pos)))))
        (local.set $pos (i32.add (local.get $pos) (i32.const 1)))
        (br $loop)
      )
    )
    (local.get $pos)
  )

  ;; Compare `len` bytes at `a` and `b`. Returns 1 if equal.
  (func $bytes_eq (param $a i32) (param $b i32) (param $len i32) (result i32)
    (local $i i32)
    (local.set $i (i32.const 0))
    (block $done
      (loop $loop
        (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
        (if (i32.ne
              (i32.load8_u (i32.add (local.get $a) (local.get $i)))
              (i32.load8_u (i32.add (local.get $b) (local.get $i))))
          (then (return (i32.const 0)))
        )
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $loop)
      )
    )
    (i32.const 1)
  )

  ;; Skips one JSON value starting at `pos`. Returns position after value.
  (func $skip_json_val (param $pos i32) (param $end i32) (result i32)
    (local $b i32)
    (local $depth i32)
    (local $in_str i32)
    (local $esc i32)
    (local.set $pos (call $skip_ws (local.get $pos) (local.get $end)))
    (if (i32.ge_u (local.get $pos) (local.get $end))
      (then (return (local.get $pos)))
    )
    (local.set $b (i32.load8_u (local.get $pos)))
    ;; Object or array
    (if (i32.or (i32.eq (local.get $b) (i32.const 123)) (i32.eq (local.get $b) (i32.const 91)))
      (then
        (local.set $depth (i32.const 0))
        (local.set $in_str (i32.const 0))
        (local.set $esc (i32.const 0))
        (block $done
          (loop $loop
            (br_if $done (i32.ge_u (local.get $pos) (local.get $end)))
            (local.set $b (i32.load8_u (local.get $pos)))
            (local.set $pos (i32.add (local.get $pos) (i32.const 1)))
            (if (local.get $in_str)
              (then
                (if (local.get $esc)
                  (then (local.set $esc (i32.const 0)))
                  (else
                    (if (i32.eq (local.get $b) (i32.const 92))
                      (then (local.set $esc (i32.const 1)))
                      (else
                        (if (i32.eq (local.get $b) (i32.const 34))
                          (then (local.set $in_str (i32.const 0)))
                        )
                      )
                    )
                  )
                )
              )
              (else
                (if (i32.eq (local.get $b) (i32.const 34))
                  (then (local.set $in_str (i32.const 1)))
                )
                (if (i32.or (i32.eq (local.get $b) (i32.const 123)) (i32.eq (local.get $b) (i32.const 91)))
                  (then (local.set $depth (i32.add (local.get $depth) (i32.const 1))))
                )
                (if (i32.or (i32.eq (local.get $b) (i32.const 125)) (i32.eq (local.get $b) (i32.const 93)))
                  (then
                    (local.set $depth (i32.sub (local.get $depth) (i32.const 1)))
                    (br_if $done (i32.eqz (local.get $depth)))
                  )
                )
              )
            )
            (br $loop)
          )
        )
        (return (local.get $pos))
      )
    )
    ;; String
    (if (i32.eq (local.get $b) (i32.const 34))
      (then
        (local.set $pos (i32.add (local.get $pos) (i32.const 1)))
        (local.set $esc (i32.const 0))
        (block $sdone
          (loop $sloop
            (br_if $sdone (i32.ge_u (local.get $pos) (local.get $end)))
            (local.set $b (i32.load8_u (local.get $pos)))
            (local.set $pos (i32.add (local.get $pos) (i32.const 1)))
            (if (local.get $esc)
              (then (local.set $esc (i32.const 0)))
              (else
                (if (i32.eq (local.get $b) (i32.const 92))
                  (then (local.set $esc (i32.const 1)))
                  (else
                    (br_if $sdone (i32.eq (local.get $b) (i32.const 34)))
                  )
                )
              )
            )
            (br $sloop)
          )
        )
        (return (local.get $pos))
      )
    )
    ;; Number, boolean, null
    (block $pdone
      (loop $ploop
        (br_if $pdone (i32.ge_u (local.get $pos) (local.get $end)))
        (local.set $b (i32.load8_u (local.get $pos)))
        (br_if $pdone (i32.eq (local.get $b) (i32.const 44)))
        (br_if $pdone (i32.eq (local.get $b) (i32.const 125)))
        (br_if $pdone (i32.eq (local.get $b) (i32.const 93)))
        (br_if $pdone (call $is_ws (local.get $b)))
        (local.set $pos (i32.add (local.get $pos) (i32.const 1)))
        (br $ploop)
      )
    )
    (local.get $pos)
  )

  ;; Finds a top-level key in a JSON object at [ptr..ptr+len].
  ;; Sets $found=1 and returns value start offset if found; otherwise $found=0.
  (func $find_key (param $ptr i32) (param $len i32) (param $key_ptr i32) (param $key_len i32) (result i32)
    (local $pos i32)
    (local $end i32)
    (local $kstart i32)
    (local $kend i32)
    (local $b i32)
    (global.set $found (i32.const 0))
    (local.set $end (i32.add (local.get $ptr) (local.get $len)))
    (local.set $pos (call $skip_ws (local.get $ptr) (local.get $end)))
    (if (i32.or (i32.ge_u (local.get $pos) (local.get $end)) (i32.ne (i32.load8_u (local.get $pos)) (i32.const 123)))
      (then (return (i32.const 0)))
    )
    (local.set $pos (i32.add (local.get $pos) (i32.const 1)))
    (block $done
      (loop $loop
        (local.set $pos (call $skip_ws (local.get $pos) (local.get $end)))
        (br_if $done (i32.ge_u (local.get $pos) (local.get $end)))
        (local.set $b (i32.load8_u (local.get $pos)))
        (br_if $done (i32.eq (local.get $b) (i32.const 125)))
        (if (i32.eq (local.get $b) (i32.const 44))
          (then
            (local.set $pos (i32.add (local.get $pos) (i32.const 1)))
            (br $loop)
          )
        )
        (local.set $kstart (local.get $pos))
        (local.set $kend (call $skip_json_val (local.get $pos) (local.get $end)))
        (local.set $pos (call $skip_ws (local.get $kend) (local.get $end)))
        (br_if $done (i32.ge_u (local.get $pos) (local.get $end)))
        (br_if $done (i32.ne (i32.load8_u (local.get $pos)) (i32.const 58)))
        (local.set $pos (call $skip_ws (i32.add (local.get $pos) (i32.const 1)) (local.get $end)))
        (if (i32.and
              (i32.eq (i32.sub (local.get $kend) (local.get $kstart)) (local.get $key_len))
              (call $bytes_eq (local.get $kstart) (local.get $key_ptr) (local.get $key_len)))
          (then
            (global.set $found (i32.const 1))
            (return (local.get $pos))
          )
        )
        (local.set $pos (call $skip_json_val (local.get $pos) (local.get $end)))
        (br $loop)
      )
    )
    (i32.const 0)
  )

  ;; Parses a JSON number starting at `pos`. Supports optional -, fraction, and e/E exponent.
  (func $parse_f64 (param $pos i32) (param $end i32) (result f64)
    (local $neg i32)
    (local $val f64)
    (local $scale f64)
    (local $b i32)
    (local $exp_neg i32)
    (local $exp i32)
    (local.set $neg (i32.const 0))
    (local.set $val (f64.const 0.0))
    (local.set $pos (call $skip_ws (local.get $pos) (local.get $end)))
    (if (i32.and (i32.lt_u (local.get $pos) (local.get $end)) (i32.eq (i32.load8_u (local.get $pos)) (i32.const 45)))
      (then
        (local.set $neg (i32.const 1))
        (local.set $pos (i32.add (local.get $pos) (i32.const 1)))
      )
    )
    (block $int_done
      (loop $int_loop
        (br_if $int_done (i32.ge_u (local.get $pos) (local.get $end)))
        (local.set $b (i32.load8_u (local.get $pos)))
        (br_if $int_done (i32.or (i32.lt_u (local.get $b) (i32.const 48)) (i32.gt_u (local.get $b) (i32.const 57))))
        (local.set $val (f64.add (f64.mul (local.get $val) (f64.const 10.0)) (f64.convert_i32_u (i32.sub (local.get $b) (i32.const 48)))))
        (local.set $pos (i32.add (local.get $pos) (i32.const 1)))
        (br $int_loop)
      )
    )
    (if (i32.and (i32.lt_u (local.get $pos) (local.get $end)) (i32.eq (i32.load8_u (local.get $pos)) (i32.const 46)))
      (then
        (local.set $pos (i32.add (local.get $pos) (i32.const 1)))
        (local.set $scale (f64.const 0.1))
        (block $frac_done
          (loop $frac_loop
            (br_if $frac_done (i32.ge_u (local.get $pos) (local.get $end)))
            (local.set $b (i32.load8_u (local.get $pos)))
            (br_if $frac_done (i32.or (i32.lt_u (local.get $b) (i32.const 48)) (i32.gt_u (local.get $b) (i32.const 57))))
            (local.set $val (f64.add (local.get $val) (f64.mul (f64.convert_i32_u (i32.sub (local.get $b) (i32.const 48))) (local.get $scale))))
            (local.set $scale (f64.mul (local.get $scale) (f64.const 0.1)))
            (local.set $pos (i32.add (local.get $pos) (i32.const 1)))
            (br $frac_loop)
          )
        )
      )
    )
    (if (i32.and (i32.lt_u (local.get $pos) (local.get $end))
          (i32.or (i32.eq (i32.load8_u (local.get $pos)) (i32.const 101))
                  (i32.eq (i32.load8_u (local.get $pos)) (i32.const 69))))
      (then
        (local.set $pos (i32.add (local.get $pos) (i32.const 1)))
        (local.set $exp_neg (i32.const 0))
        (if (i32.lt_u (local.get $pos) (local.get $end))
          (then
            (if (i32.eq (i32.load8_u (local.get $pos)) (i32.const 45))
              (then
                (local.set $exp_neg (i32.const 1))
                (local.set $pos (i32.add (local.get $pos) (i32.const 1)))
              )
              (else
                (if (i32.eq (i32.load8_u (local.get $pos)) (i32.const 43))
                  (then (local.set $pos (i32.add (local.get $pos) (i32.const 1))))
                )
              )
            )
          )
        )
        (local.set $exp (i32.const 0))
        (block $exp_done
          (loop $exp_loop
            (br_if $exp_done (i32.ge_u (local.get $pos) (local.get $end)))
            (local.set $b (i32.load8_u (local.get $pos)))
            (br_if $exp_done (i32.or (i32.lt_u (local.get $b) (i32.const 48)) (i32.gt_u (local.get $b) (i32.const 57))))
            (local.set $exp (i32.add (i32.mul (local.get $exp) (i32.const 10)) (i32.sub (local.get $b) (i32.const 48))))
            (local.set $pos (i32.add (local.get $pos) (i32.const 1)))
            (br $exp_loop)
          )
        )
        (block $mul_done
          (loop $mul_loop
            (br_if $mul_done (i32.eqz (local.get $exp)))
            (if (local.get $exp_neg)
              (then (local.set $val (f64.div (local.get $val) (f64.const 10.0))))
              (else (local.set $val (f64.mul (local.get $val) (f64.const 10.0))))
            )
            (local.set $exp (i32.sub (local.get $exp) (i32.const 1)))
            (br $mul_loop)
          )
        )
      )
    )
    (if (local.get $neg)
      (then (return (f64.neg (local.get $val))))
    )
    (local.get $val)
  )

  ;; Parses an unsigned 64-bit integer starting at `pos`.
  (func $parse_u64 (param $pos i32) (param $end i32) (result i64)
    (local $val i64)
    (local $b i32)
    (local.set $val (i64.const 0))
    (local.set $pos (call $skip_ws (local.get $pos) (local.get $end)))
    (block $done
      (loop $loop
        (br_if $done (i32.ge_u (local.get $pos) (local.get $end)))
        (local.set $b (i32.load8_u (local.get $pos)))
        (br_if $done (i32.or (i32.lt_u (local.get $b) (i32.const 48)) (i32.gt_u (local.get $b) (i32.const 57))))
        (local.set $val (i64.add (i64.mul (local.get $val) (i64.const 10)) (i64.extend_i32_u (i32.sub (local.get $b) (i32.const 48)))))
        (local.set $pos (i32.add (local.get $pos) (i32.const 1)))
        (br $loop)
      )
    )
    (local.get $val)
  )

  ;; ABI v1 entrypoint: reads JSON request at [ptr..ptr+len], returns (out_len << 32) | out_ptr.
  (func (export "run") (param $ptr i32) (param $len i32) (result i64)
    (local $req_end i32)
    (local $val_pos i32)
    (local $in_end i32)
    (local $steps i32)
    (local $step_height f64)
    (local $step_depth f64)
    (local $width f64)
    (local $seed i64)
    (local $i i32)
    (local $center_y f64)
    (local $center_z f64)

    (local.set $req_end (i32.add (local.get $ptr) (local.get $len)))
    ;; Defaults
    (local.set $steps (i32.const 10))
    (local.set $step_height (f64.const 0.18))
    (local.set $step_depth (f64.const 0.28))
    (local.set $width (f64.const 1.0))
    (local.set $seed (i64.const 0))

    ;; Extract top-level "seed" if present
    (local.set $val_pos (call $find_key (local.get $ptr) (local.get $len) (i32.const 1116) (i32.const 6)))
    (if (global.get $found)
      (then (local.set $seed (call $parse_u64 (local.get $val_pos) (local.get $req_end))))
    )

    ;; Locate "input" object
    (local.set $val_pos (call $find_key (local.get $ptr) (local.get $len) (i32.const 1024) (i32.const 7)))
    (if (global.get $found)
      (then
        (local.set $in_end (call $skip_json_val (local.get $val_pos) (local.get $req_end)))
        (global.set $obj_ptr (local.get $val_pos))
        (global.set $obj_len (i32.sub (local.get $in_end) (local.get $val_pos)))

        (local.set $val_pos (call $find_key (global.get $obj_ptr) (global.get $obj_len) (i32.const 1040) (i32.const 7)))
        (if (global.get $found)
          (then (local.set $steps (i32.wrap_i64 (call $parse_u64 (local.get $val_pos) (local.get $in_end)))))
        )
        (local.set $val_pos (call $find_key (global.get $obj_ptr) (global.get $obj_len) (i32.const 1056) (i32.const 13)))
        (if (global.get $found)
          (then (local.set $step_height (call $parse_f64 (local.get $val_pos) (local.get $in_end))))
        )
        (local.set $val_pos (call $find_key (global.get $obj_ptr) (global.get $obj_len) (i32.const 1080) (i32.const 12)))
        (if (global.get $found)
          (then (local.set $step_depth (call $parse_f64 (local.get $val_pos) (local.get $in_end))))
        )
        (local.set $val_pos (call $find_key (global.get $obj_ptr) (global.get $obj_len) (i32.const 1100) (i32.const 7)))
        (if (global.get $found)
          (then (local.set $width (call $parse_f64 (local.get $val_pos) (local.get $in_end))))
        )
        (local.set $val_pos (call $find_key (global.get $obj_ptr) (global.get $obj_len) (i32.const 1116) (i32.const 6)))
        (if (global.get $found)
          (then (local.set $seed (call $parse_u64 (local.get $val_pos) (local.get $in_end))))
        )
      )
    )

    ;; Validate ranges
    (if (i32.or (i32.lt_s (local.get $steps) (i32.const 1)) (i32.gt_s (local.get $steps) (i32.const 1000)))
      (then (unreachable))
    )
    (if (i32.or
          (f64.le (local.get $step_height) (f64.const 0.0))
          (i32.or (f64.le (local.get $step_depth) (f64.const 0.0))
                  (f64.le (local.get $width) (f64.const 0.0))))
      (then (unreachable))
    )

    ;; Initialize output buffer at top of heap
    (global.set $out_ptr (i32.and (i32.add (global.get $heap) (i32.const 7)) (i32.const -8)))
    (global.set $out_len (i32.const 0))

    (call $push_str (i32.const 1200) (i32.const 15))
    (local.set $i (i32.const 0))
    (block $done
      (loop $step_loop
        (br_if $done (i32.ge_u (local.get $i) (local.get $steps)))
        (if (i32.gt_u (local.get $i) (i32.const 0))
          (then (call $push_byte (i32.const 44)))
        )
        (local.set $center_y (f64.mul (f64.add (f64.convert_i32_u (local.get $i)) (f64.const 0.5)) (local.get $step_depth)))
        (local.set $center_z (f64.mul (f64.add (f64.convert_i32_u (local.get $i)) (f64.const 0.5)) (local.get $step_height)))

        (call $push_str (i32.const 1224) (i32.const 48))
        (call $push_u64 (i64.extend_i32_u (local.get $i)))
        (call $push_str (i32.const 1280) (i32.const 24))
        (call $push_f64 (local.get $width))
        (call $push_byte (i32.const 44))
        (call $push_f64 (local.get $step_depth))
        (call $push_byte (i32.const 44))
        (call $push_f64 (local.get $step_height))
        (call $push_str (i32.const 1312) (i32.const 19))
        (call $push_f64 (local.get $center_y))
        (call $push_byte (i32.const 44))
        (call $push_f64 (local.get $center_z))
        (call $push_str (i32.const 1344) (i32.const 3))

        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $step_loop)
      )
    )
    (call $push_str (i32.const 1360) (i32.const 19))
    (call $push_u64 (local.get $seed))
    (call $push_str (i32.const 1392) (i32.const 14))
    (call $push_f64 (local.get $step_depth))
    (call $push_str (i32.const 1416) (i32.const 15))
    (call $push_f64 (local.get $step_height))
    (call $push_str (i32.const 1440) (i32.const 9))
    (call $push_u64 (i64.extend_i32_u (local.get $steps)))
    (call $push_str (i32.const 1460) (i32.const 16))
    (call $push_f64 (f64.mul (f64.convert_i32_u (local.get $steps)) (local.get $step_height)))
    (call $push_str (i32.const 1488) (i32.const 9))
    (call $push_f64 (local.get $width))
    (call $push_byte (i32.const 125))
    (call $push_byte (i32.const 125))

    (global.set $heap (i32.add (global.get $out_ptr) (global.get $out_len)))
    (i64.or
      (i64.shl (i64.extend_i32_u (global.get $out_len)) (i64.const 32))
      (i64.extend_i32_u (global.get $out_ptr))
    )
  )
)
