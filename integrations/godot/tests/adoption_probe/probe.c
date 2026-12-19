// Minimal GDExtension used only by Semwright's adoption contract test. It registers one node
// class, AdoptionProbe (a Node3D), so the test can prove that nodes whose class comes from a
// native extension are recognized and protected. It has no behavior of its own.
//
// Build: gcc -std=c11 -shared -fPIC -I <dir with gdextension_interface.h> probe.c -o libadoption_probe.so
// (dump the header with `godot --headless --dump-gdextension-interface`).
// The contract runs it from a headless script with a prepared .godot/extension_list.cfg. It is
// not meant for the editor: Godot 4.7.2 crashes on exit after an editor import of this probe,
// which was not investigated further because the contract never needs the editor.
#include <stdint.h>
#include <string.h>

#include "gdextension_interface.h"

static GDExtensionClassLibraryPtr library;
static GDExtensionInterfaceStringNameNewWithLatin1Chars string_name_new;
static GDExtensionInterfaceClassdbConstructObject2 construct_object;
static GDExtensionInterfaceObjectSetInstance set_instance;
static GDExtensionInterfaceClassdbRegisterExtensionClass6 register_class;
static GDExtensionInterfaceClassdbUnregisterExtensionClass unregister_class;

// StringName is a single pointer; these are created once and live as long as the library.
static uint64_t class_name;
static uint64_t parent_name;

static GDExtensionObjectPtr create_instance(void *userdata, GDExtensionBool notify_postinitialize) {
    (void)userdata;
    (void)notify_postinitialize;
    GDExtensionObjectPtr object = construct_object(&parent_name);
    set_instance(object, &class_name, (GDExtensionClassInstancePtr)object);
    return object;
}

static void free_instance(void *userdata, GDExtensionClassInstancePtr instance) {
    (void)userdata;
    (void)instance;
}

static void initialize(void *userdata, GDExtensionInitializationLevel level) {
    (void)userdata;
    if (level != GDEXTENSION_INITIALIZATION_SCENE) {
        return;
    }
    string_name_new(&class_name, "AdoptionProbe", 1);
    string_name_new(&parent_name, "Node3D", 1);
    GDExtensionClassCreationInfo6 info;
    memset(&info, 0, sizeof(info));
    info.is_exposed = 1;
    info.create_instance_func = create_instance;
    info.free_instance_func = free_instance;
    register_class(library, &class_name, &parent_name, &info);
}

static void deinitialize(void *userdata, GDExtensionInitializationLevel level) {
    (void)userdata;
    if (level == GDEXTENSION_INITIALIZATION_SCENE) {
        unregister_class(library, &class_name);
    }
}

GDExtensionBool adoption_probe_init(
    GDExtensionInterfaceGetProcAddress get_proc_address,
    GDExtensionClassLibraryPtr p_library,
    GDExtensionInitialization *initialization) {
    library = p_library;
    string_name_new = (GDExtensionInterfaceStringNameNewWithLatin1Chars)get_proc_address("string_name_new_with_latin1_chars");
    construct_object = (GDExtensionInterfaceClassdbConstructObject2)get_proc_address("classdb_construct_object2");
    set_instance = (GDExtensionInterfaceObjectSetInstance)get_proc_address("object_set_instance");
    register_class = (GDExtensionInterfaceClassdbRegisterExtensionClass6)get_proc_address("classdb_register_extension_class6");
    unregister_class = (GDExtensionInterfaceClassdbUnregisterExtensionClass)get_proc_address("classdb_unregister_extension_class");
    if (!string_name_new || !construct_object || !set_instance || !register_class || !unregister_class) {
        return 0;
    }
    initialization->minimum_initialization_level = GDEXTENSION_INITIALIZATION_SCENE;
    initialization->userdata = 0;
    initialization->initialize = initialize;
    initialization->deinitialize = deinitialize;
    return 1;
}
