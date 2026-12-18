"""Check the call library on Apple Silicon without a Telegram account."""
import ctypes
import pathlib
import re
import sys

library = ctypes.CDLL(str(pathlib.Path(sys.argv[1]).resolve()))
source = pathlib.Path('core/src/calls/ntg.rs').read_text()
names = re.findall(r'^\s+(\w+): unsafe extern "C" fn', source, re.M)
assert 'connect_p2p' in names
for name in names:
    getattr(library, 'ntg_' + name)
library.ntg_get_version.restype = ctypes.c_char_p
assert library.ntg_get_version() == b'3.0.7'
library.ntg_instance_create.restype = ctypes.c_void_p
library.ntg_instance_destroy.argtypes = [ctypes.c_void_p]
library.ntg_instance_destroy.restype = None
handle = library.ntg_instance_create()
assert handle
library.ntg_instance_destroy(handle)
print('NTgCalls 3.0.7:', len(names), 'symbols and instance lifecycle OK')