# Keep Kotlinx Serialization generated serializers for control-plane wire types.
-keepattributes *Annotation*, InnerClasses
-dontnote kotlinx.serialization.AnnotationsKt
-keepclassmembers class com.lunamobile.client.protocol.** {
    *** Companion;
}
-keepclasseswithmembers class com.lunamobile.client.protocol.** {
    kotlinx.serialization.KSerializer serializer(...);
}
-keepclassmembers class com.lunamobile.client.security.PairingQrPayload {
    *** Companion;
}
-keepclasseswithmembers class com.lunamobile.client.security.PairingQrPayload {
    kotlinx.serialization.KSerializer serializer(...);
}
