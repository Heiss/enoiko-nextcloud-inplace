# Builds the enoiko-nc-dropin image (FROM scratch) from upstream's Dockerfile without copying it.
# Run from the repository root:
#
#   docker buildx bake -f inplace/docker/docker-bake.hcl
#
# Paths below are relative to that working directory.

variable "OXICLOUD_VERSION" { default = "" }
variable "GITHUB_SHA" { default = "" }
variable "GITHUB_REF_NAME" { default = "" }
variable "TAG" { default = "enoiko-nc-dropin:latest" }

group "default" {
  targets = ["scratch"]
}

# Upstream's build, unchanged, stopped at the stage that holds the binary
# and the SPA. Never pushed; only consumed below.
target "app" {
  context    = "."
  dockerfile = "Dockerfile"
  target     = "app"
  args = {
    OXICLOUD_VERSION = OXICLOUD_VERSION
    GITHUB_SHA       = GITHUB_SHA
    GITHUB_REF_NAME  = GITHUB_REF_NAME
  }
}

target "scratch" {
  context    = "inplace/docker"
  dockerfile = "scratch.Dockerfile"
  contexts   = { app = "target:app" }
  args       = { OXICLOUD_VERSION = OXICLOUD_VERSION }
  tags       = [TAG]
}
