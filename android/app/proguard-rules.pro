# Preserve JNI entrypoints & callbacks called from liboxide_android_core.so
-keep class com.oxideplay.client.nativecore.OxideNative { *; }
-keep interface com.oxideplay.client.nativecore.OxideSessionCallback { *; }
-keepclassmembers class * implements com.oxideplay.client.nativecore.OxideSessionCallback {
    <methods>;
}

# Preserve kotlinx.serialization models & generated serializers
-keepattributes *Annotation*, InnerClasses
-keepclassmembers class kotlinx.serialization.json.** { *; }
-keep,includedescriptorclasses class com.oxideplay.client.nativecore.DiscoveredHost** { *; }
-keep,includedescriptorclasses class com.oxideplay.client.data.** { *; }
