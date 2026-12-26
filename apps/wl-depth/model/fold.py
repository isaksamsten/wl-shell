# /// script
# requires-python = ">=3.12"
# dependencies = ["onnx==1.24.0", "onnxsim==0.9.0", "protobuf==7.37.1", "numpy==2.5.5"]
# ///
"""Make wl-depth's model file from the published one.

    uv run apps/wl-depth/model/fold.py model.onnx depth-model-1.onnx

`model.onnx` is Depth Anything V2 Small (Apache-2.0):
https://huggingface.co/onnx-community/depth-anything-v2-small/blob/main/onnx/model.onnx

tract has no cubic Resize, which the position embedding uses. With a fixed
input size that node is a constant, so it is folded away here. The result is
uploaded by hand, to a GitHub release named by wl-shell-depth's MODEL. Its size
and SHA-256 go in ../src/model.rs.
"""

import hashlib
import sys

import onnx
import onnxsim

PUBLISHED = "afb6a5c28f3b6bf1618c6e43f02073ef9dfdc70e937502d51603e57b0a1df10c"
INPUT = [1, 3, 518, 826]


def sha256(path):
    with open(path, "rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


if len(sys.argv) != 3:
    sys.exit("usage: fold.py PUBLISHED.onnx OUT.onnx")
source, out = sys.argv[1:]
if sha256(source) != PUBLISHED:
    sys.exit(f"{source}: not the published file (SHA-256 {PUBLISHED})")

model, ok = onnxsim.simplify(onnx.load(source), overwrite_input_shapes={"pixel_values": INPUT})
if not ok:
    sys.exit("the folded model doesn't match the published one")
for node in model.graph.node:
    if node.op_type == "Resize" and any(a.name == "mode" and a.s == b"cubic" for a in node.attribute):
        sys.exit(f"{node.name}: still a cubic Resize")
onnx.save(model, out)
with open(out, "rb") as f:
    size = f.seek(0, 2)
print(f"{out}: {size} bytes, SHA-256 {sha256(out)}")

