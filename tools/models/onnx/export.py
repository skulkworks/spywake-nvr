"""Exports the plain graph of an RF-DETR checkpoint to the two ONNX files of a Linux package. build.sh runs it.

  export.py CHECKPOINT small|medium|large SIDE OUT_DIR     writes model-fp32.onnx and model-fp16.onnx

One input `image`, 1x3xSxS Float32, RGB 0 to 255, already letterboxed; outputs `boxes` 1x300x4 (cx cy w h in fractions of
the input) and `scores` 1x300x91 (sigmoid), Float32 in both files. The graph is the one ../convert.py gives Core ML for the
Mac's plain package: both take it from its Detector.
"""

import sys
from pathlib import Path

import onnx
import onnxruntime
import torch
from onnxconverter_common import float16

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from convert import Detector  # noqa: E402


def fold(path):
    """The graph with its constant parts worked out (sizes, position tables), by ONNX Runtime's basic, portable passes."""
    folded_path = Path(f"{path}.folded")
    options = onnxruntime.SessionOptions()
    options.graph_optimization_level = onnxruntime.GraphOptimizationLevel.ORT_ENABLE_BASIC
    options.optimized_model_filepath = str(folded_path)
    # Without this, every linear layer becomes a Gemm between two Reshapes.
    onnxruntime.InferenceSession(
        str(path), options, providers=["CPUExecutionProvider"], disabled_optimizers=["MatMulAddFusion"]
    )
    folded = onnx.load(str(folded_path))
    folded_path.unlink()
    return onnx.shape_inference.infer_shapes(folded)


def to_half(fp32):
    """The graph in Float16 with Float32 at both ends.

    The converter leaves the graph's own casts to Float32 as they are though what follows them became Float16, so the
    file would not load: those casts are turned to Float16 with the rest.
    """
    half = onnx.ModelProto()
    half.CopyFrom(fp32)
    own = {n.output[0] for n in half.graph.node if n.op_type == "Cast"}
    half = float16.convert_float_to_float16(half, keep_io_types=True)
    for node in half.graph.node:
        if node.op_type == "Cast" and node.output[0] in own:
            for a in node.attribute:
                if a.name == "to" and a.i == onnx.TensorProto.FLOAT:
                    a.i = onnx.TensorProto.FLOAT16
    return half


def main():
    checkpoint, size, side, out = sys.argv[1], sys.argv[2], int(sys.argv[3]), Path(sys.argv[4])
    model = Detector("rf-detr", size, "plain", checkpoint, side).eval()
    full, half = out / "model-fp32.onnx", out / "model-fp16.onnx"
    with torch.no_grad():
        torch.onnx.export(
            model, (torch.zeros(1, 3, side, side),), str(full), input_names=["image"], output_names=["boxes", "scores"],
            opset_version=17, do_constant_folding=True, dynamo=False,
        )
    onnx.checker.check_model(onnx.load(str(full)))
    fp32 = fold(full)
    onnx.save(fp32, str(full))
    onnx.save(to_half(fp32), str(half))
    for made in (full, half):
        onnxruntime.InferenceSession(str(made), providers=["CPUExecutionProvider"])


main()
