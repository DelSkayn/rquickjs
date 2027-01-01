use alloc::boxed::Box;
use core::{
    any::{Any, TypeId},
    cell::UnsafeCell,
    ptr::NonNull,
};

use hashbrown::{hash_map::Entry, HashMap};

use crate::{
    class::{ffi::VTable, JsClass},
    qjs,
    userdata::{UserDataGuard, UserDataMap},
    Ctx, Error, JsLifetime, Object, UserDataError,
};

enum Prototype<'js> {
    None,
    /// Value inserted to signify that we are currently building the prototype.
    /// If it is reached while building a prototype, than we have a recursive definition.
    Pending,
    Some(Object<'js>),
}

pub(crate) struct ContextOpaque<'js> {
    prototypes: UnsafeCell<HashMap<TypeId, Prototype<'js>>>,
    userdata: UserDataMap,
}

impl<'js> ContextOpaque<'js> {
    pub fn new() -> Self {
        ContextOpaque {
            prototypes: UnsafeCell::new(HashMap::new()),
            userdata: UserDataMap::default(),
        }
    }

    pub fn from_context_ptr<'a>(ptr: NonNull<qjs::JSContext>) -> &'a Self {
        unsafe { &*qjs::JS_GetContextOpaque(ptr.as_ptr()).cast::<Self>() }
    }

    pub fn insert_userdata<U>(&self, data: U) -> Result<Option<Box<U>>, UserDataError<U>>
    where
        U: JsLifetime<'js>,
        U::Changed<'static>: Any,
    {
        self.userdata.insert(data)
    }

    pub fn remove_userdata<U>(&self) -> Result<Option<Box<U>>, UserDataError<()>>
    where
        U: JsLifetime<'js>,
        U::Changed<'static>: Any,
    {
        self.userdata.remove()
    }

    pub fn get_userdata<U>(&self) -> Option<UserDataGuard<U>>
    where
        U: JsLifetime<'js>,
        U::Changed<'static>: Any,
    {
        self.userdata.get()
    }

    pub fn get_or_insert_prototype<C: JsClass<'js>>(
        &self,
        ctx: &Ctx<'js>,
    ) -> Result<Option<Object<'js>>, Error> {
        unsafe {
            let vtable = VTable::get::<C>();
            let id = vtable.id();

            // Insert in two steps to that we don't hold a mutable reference across
            // recursive calls to the function.
            {
                match (*self.prototypes.get()).entry(id) {
                    Entry::Occupied(x) => match x.get() {
                        Prototype::None => return Ok(None),
                        Prototype::Pending => return Err(Error::RecursivePrototype),
                        Prototype::Some(object) => return Ok(Some(object.clone())),
                    },
                    Entry::Vacant(x) => {
                        x.insert(Prototype::Pending);
                    }
                }
            }

            match C::prototype(ctx) {
                Ok(Some(proto)) => {
                    (*self.prototypes.get()).insert(id, Prototype::Some(proto.clone()));
                    Ok(Some(proto))
                }
                Ok(None) => {
                    (*self.prototypes.get()).insert(id, Prototype::None);
                    Ok(None)
                }
                Err(e) => {
                    (*self.prototypes.get()).remove(&id);
                    Err(e)
                }
            }
        }
    }

    /// Cleans up all the internal state.
    ///
    /// Called before dropping the context to ensure that we drop everything before freeing the
    /// context.
    pub fn clear(&mut self) {
        self.prototypes.get_mut().clear();
        self.userdata.clear();
    }
}
