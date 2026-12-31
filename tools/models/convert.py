"""Convert one detector checkpoint to a batch-1 Core ML package with an IOSurface-compatible image input.

The conversion that the models were first measured with: the same
wrapper module, the same RF-DETR export passes, the same D-FINE integral rewrite and the same
`coremltools.convert` arguments, so the packages give the early prototype's outputs. fetch.sh runs it from local files
only, with the network denied. The Neural Engine graph has one more rewrite, `sample_padded`.

Usage: convert.py --converter rf-detr --size small --graph ane --input 512 --weights checkpoint.pth --output out.mlpackage
       convert.py --converter d-fine --input 640 --weights DIR --output out.mlpackage
"""

import argparse
from pathlib import Path

import coremltools as ct
import numpy as np
import torch
from torch import nn


def load_rf(size, weights):
    from rfdetr import RFDETRLarge, RFDETRMedium, RFDETRSmall

    classes = {"small": RFDETRSmall, "medium": RFDETRMedium, "large": RFDETRLarge}
    return classes[size](pretrain_weights=str(Path(weights).resolve()), device="cpu")


def sample_padded(value, grid, padding_mode, align_corners):
    """Bilinear sampling with zeros outside the map, for the decoder's cross-attention on the Neural Engine.

    The Neural Engine samples a map too, but gives other values than zero padding at its edge, which moved boxes by up
    to 0.018 of the picture. With a ring of zero cells around the map the edge it samples is ours, and the detections
    are those of sampling on the CPU, which took most of a prediction's CPU time.
    """
    height, width = value.shape[-2:]
    grid = grid * torch.tensor([width / (width + 2), height / (height + 2)])
    value = nn.functional.pad(value, (1, 1, 1, 1))
    return nn.functional.grid_sample(value, grid, padding_mode=padding_mode, align_corners=align_corners)


class Detector(nn.Module):
    """Takes the image as 0-255 RGB and returns centre boxes and per-class sigmoid scores."""

    def __init__(self, converter, size, graph, weights, side):
        super().__init__()
        self.family = converter
        if converter == "rf-detr":
            from rfdetr.export._neural_engine import neural_engine_model
            from rfdetr.models.ops.modules.ms_deform_attn import MSDeformAttn

            model = load_rf(size, weights).model.model.eval()
            model.export()
            # The prototype calls the plain graph the reference and uses the rewrite for the Neural Engine.
            self.net = model
            if graph == "ane":
                self.net = neural_engine_model(model)
                for layer in self.net.modules():
                    if isinstance(layer, MSDeformAttn):
                        layer.grid_sample = sample_padded
            self.register_buffer("mean", torch.tensor([0.485, 0.456, 0.406]).view(1, 3, 1, 1))
            self.register_buffer("std", torch.tensor([0.229, 0.224, 0.225]).view(1, 3, 1, 1))
        elif converter == "d-fine":
            from types import MethodType

            from transformers import DFineForObjectDetection
            from transformers.models.d_fine.modeling_d_fine import DFineIntegral

            # coremltools requires rank-2 linear weights; express the same expectation as a dot product.
            def integral(module, corners, project):
                distribution = corners.reshape(*corners.shape[:2], 4, module.max_num_bins + 1).softmax(-1)
                return (distribution * project).sum(-1)

            self.net = DFineForObjectDetection.from_pretrained(
                str(weights), local_files_only=True, anchor_image_size=[side, side]
            )
            for layer in self.net.modules():
                if isinstance(layer, DFineIntegral):
                    layer.forward = MethodType(integral, layer)
        else:
            raise SystemExit(f"unknown converter {converter}")

    def forward(self, image):
        if self.family == "rf-detr":
            boxes, logits = self.net((image / 255 - self.mean) / self.std)
            return boxes, logits.sigmoid()
        out = self.net(pixel_values=image / 255)
        return out.pred_boxes, out.logits.sigmoid()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--converter", required=True, choices=["rf-detr", "d-fine"])
    parser.add_argument("--size", choices=["small", "medium", "large"])
    parser.add_argument("--graph", choices=["ane", "plain"], default="plain")
    parser.add_argument("--input", type=int, required=True)
    parser.add_argument("--weights", required=True)
    parser.add_argument("--output", required=True)
    args = parser.parse_args()
    if args.converter == "rf-detr" and not args.size:
        parser.error("--converter rf-detr needs --size")

    torch.set_num_threads(2)
    sample = torch.zeros(1, 3, args.input, args.input)
    model = Detector(args.converter, args.size, args.graph, args.weights, args.input).eval()
    with torch.no_grad():
        opts = {}
        if args.converter == "rf-detr":
            from rfdetr.export._coreml.passes import rfdetr_pass_pipeline
            from rfdetr.export._coreml.torch_ops import ensure_coreml_torch_op_patches

            ensure_coreml_torch_op_patches()
            opts["pass_pipeline"] = rfdetr_pass_pipeline()
            graph = torch.export.export(model, (sample,), strict=False).run_decompositions({})
        else:
            graph = torch.jit.trace(model, sample, check_trace=False)
        package = ct.convert(
            graph,
            inputs=[ct.ImageType(name="image", shape=sample.shape)],
            # Float32 is what the server reads; from iOS 16 on the default would be Float16.
            outputs=[ct.TensorType(name=name, dtype=np.float32) for name in ("boxes", "scores")],
            convert_to="mlprogram",
            # The Neural Engine samples a map only by Float16 coordinates, which Core ML has from iOS 16 and macOS 13.
            minimum_deployment_target=ct.target.iOS16 if args.graph == "ane" else ct.target.iOS15,
            compute_precision=ct.precision.FLOAT16,
            **opts,
        )
        package.save(args.output)
    make_repeatable(Path(args.output))


def make_repeatable(output):
    """Rewrites the saved spec so a second conversion of the same checkpoint compiles to the same bytes.

    coremltools records its version, the source framework and the conversion date as free-form
    metadata, and both coremltools and coremlcompiler write those entries in an order that changes
    from one run to the next, so the compiled package and its hash would change on every build. The
    entries are dropped: the package manifest records the converter versions and the build date.
    Nothing the model computes is touched.
    """
    spec_path = output / "Data" / "com.apple.CoreML" / "model.mlmodel"
    spec = ct.proto.Model_pb2.Model()
    spec.ParseFromString(spec_path.read_bytes())
    spec.description.metadata.userDefined.clear()
    spec_path.write_bytes(spec.SerializeToString(deterministic=True))


if __name__ == "__main__":
    main()
