# The package ships a prebuilt shared library (Strata's Rust engine), so wheels are platform-specific.
from setuptools import setup
from setuptools.dist import Distribution


class BinaryDistribution(Distribution):
    def has_ext_modules(self):
        return True


setup(distclass=BinaryDistribution)
