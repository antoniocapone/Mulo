# The "torch" image, in one version for all machines and one for NVIDIA GPUs:
#
#   docker build --tag mulo/torch:cpu images/torch
#   docker build --tag mulo/torch:cuda --build-arg DEVICE=cu132 images/torch
#
# CUDA 13 dropped the GTX 10 series and older cards. Those need
# "--build-arg DEVICE=cu126 --build-arg TORCH=2.14.1" instead.
#
# Work units run with no network, so what most jobs import is installed here. A
# job can bring other libraries, but only to machines that have the same Python.
# This is why both versions of the image come from the same file.

FROM python:3.13-slim@sha256:168d3a5d10f2152f8e8d77b6843ac82c22a846cfefeef7afdf9aa630404e82a7

RUN pip install --no-cache-dir numpy==2.5.5 pillow==13.0.0 safetensors==0.8.0

ARG DEVICE=cpu
ARG TORCH=2.16.0
RUN pip install --no-cache-dir --index-url https://download.pytorch.org/whl/${DEVICE} \
    torch==${TORCH} torchvision==0.29.1

# Those two are made for one device, so a job cannot bring others in their place.
RUN printf "torch==${TORCH}\ntorchvision==0.29.1\n" > /etc/keep.txt
ENV PIP_CONSTRAINT=/etc/keep.txt

# Two images with the same text here must give the same results.
LABEL mulo.contents="torch ${TORCH} for ${DEVICE}, torchvision 0.29.1, numpy 2.5.5, pillow 13.0.0, safetensors 0.8.0"

# Units run as "nobody" (65534) and may write only to /out and /tmp.
RUN install --directory --owner=65534 --group=65534 /out
USER 65534:65534
ENV HOME=/tmp PYTHONUNBUFFERED=1 PYTHONDONTWRITEBYTECODE=1

# CUDA repeats its results exactly only when this is set.
ENV CUBLAS_WORKSPACE_CONFIG=:4096:8
