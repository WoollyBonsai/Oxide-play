# Preserve JNI callbacks called from liboxide_android_core.so
-keep class com.oxideplay.client.nativecore.OxideNative { *; }
-keep interface com.oxideplay.client.nativecore.OxideSessionCallback { *; }
-keepclassmembers class * implements com.oxideplay.client.nativecore.OxideSessionCallback {
    <methods>;
}
