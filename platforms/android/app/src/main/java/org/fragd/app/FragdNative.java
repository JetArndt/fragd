package org.fragd.app;

/** JNI bridge into the Rust engine (libfragd_core.so). */
final class FragdNative {
    static {
        System.loadLibrary("fragd_core");
    }

    private FragdNative() {
    }

    static native long nativeCreate(String configJson);

    static native String nativeCommand(long handle, String commandJson);

    static native String nativePoll(long handle);

    static native String nativePendingRequests(long handle);

    static native void nativeDestroy(long handle);
}
